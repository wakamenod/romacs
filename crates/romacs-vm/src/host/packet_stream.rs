//! Worker VMs' packets on macOS, which has no unix `SOCK_SEQPACKET`: a
//! `SOCK_STREAM` pair keeps the seqpacket contract of `send_packet` and
//! `recv_packet` (host/isolate.rs), a packet sent whole or `WouldBlock`,
//! received whole with its descriptors, `None` once the peer has closed.
//!
//! A packet travels as `[u32 LE length][bytes]` in one `sendmsg`, its
//! descriptors beside it. The send low-water mark (`SO_SNDLOWAT`) is the
//! largest packet with its descriptor's control data, so a send writes all
//! of a packet or nothing (setsockopt(2): no data until room for the
//! smaller of the mark and the whole request; XNU's sosend counts the
//! control data in the request, and takes its room first): every packet is
//! one append to the stream, and a readable stream holds whole packets. The receive needs no state: the length, with
//! control room for the packet's descriptors, then exactly that many
//! bytes. XNU never runs a receive from earlier bytes into a segment that
//! carries descriptors, so those that arrive with a length are its
//! packet's. A send that carries a descriptor may fail with `EMSGSIZE`
//! while the peer is full, having written nothing: it waits as a full
//! buffer does.
use std::io;
use std::mem::MaybeUninit;
use std::os::fd::{AsFd, BorrowedFd, OwnedFd};

use rustix::io::Errno;
use rustix::net::{RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer, SendAncillaryMessage, SendFlags};

use super::{os, sys};

/// The largest packet a send writes whole.
pub(super) const LARGEST: usize = 8 * 1024;
/// A packet's length, before it.
const LENGTH: usize = 4;
/// The control data of a packet's descriptor, the one a send carries.
const CONTROL: usize = rustix::cmsg_space!(ScmRights(1));
/// The send low-water mark: room for the largest packet whole.
const LOW_WATER: usize = LENGTH + LARGEST + CONTROL;
/// Each end's send and receive buffer: room for several of the largest
/// packets, so a full peer is a bounded queue, not one packet.
const BUFFER: usize = 64 * 1024;
/// The most descriptors one message carries on macOS: XNU takes a sender's
/// control data into one 2048-byte mbuf cluster (`romacs_record`'s sys.rs).
/// It installs each one a message carries, and names only those the
/// receive has room for, so the room is for all of them.
const MOST_FDS: usize = 254;
/// The most descriptors a packet may carry, as Linux's receive has room for.
const PACKET_FDS: usize = 8;

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// A connected pair of close-on-exec, nonblocking stream sockets that raise
/// no SIGPIPE, each with its buffers and its send low-water mark set.
pub(super) fn pair() -> io::Result<(OwnedFd, OwnedFd)> {
    let (a, b) = super::platform::socketpair(rustix::net::SocketType::STREAM, true).map_err(os)?;
    for end in [&a, &b] {
        rustix::net::sockopt::set_socket_send_buffer_size(end, BUFFER)?;
        rustix::net::sockopt::set_socket_recv_buffer_size(end, BUFFER)?;
        sys::set_send_low_water(end.as_fd(), LOW_WATER)?;
        // The kernel clamps the mark to the buffer: a smaller one would let
        // a send write part of a packet.
        if sys::send_low_water(end.as_fd())? < LOW_WATER {
            return Err(io::Error::other("an isolate socket's send low-water mark is below its largest packet"));
        }
    }
    Ok((a, b))
}

/// BYTES as one packet on SOCKET, FD beside it: whole, or `WouldBlock`.
pub(super) fn send(socket: BorrowedFd<'_>, bytes: &[u8], fd: Option<BorrowedFd<'_>>) -> io::Result<()> {
    if bytes.len() > LARGEST {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "isolate packet larger than a stream sends whole"));
    }
    let length = u32::try_from(bytes.len()).map_err(|_| invalid("isolate packet length"))?.to_le_bytes();
    let fds = fd.as_slice();
    let mut space = [MaybeUninit::uninit(); CONTROL];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !fds.is_empty() {
        control.push(SendAncillaryMessage::ScmRights(fds));
    }
    loop {
        match rustix::net::sendmsg(socket, &[io::IoSlice::new(&length), io::IoSlice::new(bytes)], &mut control, SendFlags::empty()) {
            Ok(sent) if sent == LENGTH + bytes.len() => return Ok(()),
            Ok(_) => return Err(io::Error::other("isolate packet sent in part: the stream is out of step")),
            Err(Errno::INTR) => {}
            Err(Errno::MSGSIZE) if fd.is_some() => return Err(io::ErrorKind::WouldBlock.into()),
            Err(error) => return Err(os(error)),
        }
    }
}

/// One packet from SOCKET, up to CAPACITY bytes, with its descriptors
/// (close-on-exec); None once the peer has closed. A packet longer than
/// CAPACITY, or with more descriptors than a packet carries, is read
/// whole, so the stream stays in step, and refused.
pub(super) fn recv(socket: BorrowedFd<'_>, capacity: usize) -> io::Result<Option<(Vec<u8>, Vec<OwnedFd>)>> {
    let mut length = [0u8; LENGTH];
    let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(MOST_FDS))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let received = loop {
        match rustix::net::recvmsg(socket, &mut [io::IoSliceMut::new(&mut length)], &mut control, RecvFlags::empty()) {
            Ok(received) => break received,
            Err(Errno::INTR) => {}
            Err(error) => return Err(os(error)),
        }
    };
    let fds: Vec<OwnedFd> = control.drain().flat_map(|message| match message {
        RecvAncillaryMessage::ScmRights(fds) => fds.collect(),
        _ => Vec::new(),
    }).collect();
    // macOS cannot ask for them close-on-exec as they arrive (no
    // MSG_CMSG_CLOEXEC), so each is marked here, right after the receive.
    // Until then a program another thread executes could inherit one: the
    // host's own spawns pass none (`POSIX_SPAWN_CLOEXEC_DEFAULT`, host/sys.rs),
    // but a spawn outside the host, through std's Command, can.
    for fd in &fds { rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?; }
    if received.bytes == 0 && fds.is_empty() { return Ok(None); }
    if received.bytes != LENGTH { return Err(invalid("short isolate packet length")); }
    let length = u32::from_le_bytes(length) as usize;
    if length > LARGEST { return Err(invalid("isolate packet longer than any sent: the stream is out of step")); }
    let bytes = body(socket, length)?;
    // Dropping FDS closes every one that came.
    if received.flags.contains(ReturnFlags::CTRUNC) || fds.len() > PACKET_FDS {
        return Err(invalid("isolate packet carried more descriptors than a packet may"));
    }
    if length > capacity { return Err(invalid("isolate packet larger than its buffer")); }
    Ok(Some((bytes, fds)))
}

/// The LENGTH bytes after a packet's length, which arrived with it.
fn body(socket: BorrowedFd<'_>, length: usize) -> io::Result<Vec<u8>> {
    let mut bytes = vec![0u8; length];
    let mut read = 0;
    while read < length {
        match rustix::net::recv(socket, &mut bytes[read..], RecvFlags::empty()) {
            Ok((0, _)) => return Err(invalid("isolate packet cut short by the close")),
            Ok((got, _)) => read += got,
            Err(Errno::INTR) => {}
            Err(Errno::AGAIN) => return Err(invalid("isolate packet arrived in part")),
            Err(error) => return Err(os(error)),
        }
    }
    Ok(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Packets of every size up to the largest, a descriptor beside every
    /// seventh, through a pair whose reader drains at random: each comes
    /// whole, in order, with its own descriptor and no other.
    #[test]
    fn packets_cross_a_stream_whole_in_order_with_their_descriptors() {
        const COUNT: u32 = 20_000;
        let (sender, receiver) = pair().unwrap();
        let (marker, _other) = rustix::pipe::pipe().unwrap();
        let writer = std::thread::spawn(move || {
            let mut waits = 0u32;
            for i in 0..COUNT {
                let len = 4 + (i as usize * 7919) % (LARGEST - 4);
                let mut bytes = vec![(i % 251) as u8; len];
                bytes[..4].copy_from_slice(&i.to_le_bytes());
                let fd = (i % 7 == 0).then(|| marker.as_fd());
                loop {
                    match send(sender.as_fd(), &bytes, fd) {
                        Ok(()) => break,
                        Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                            waits += 1;
                            let mut set = [rustix::event::PollFd::new(&sender, rustix::event::PollFlags::OUT)];
                            rustix::event::poll(&mut set, None).unwrap();
                        }
                        Err(e) => panic!("send {i}: {e}"),
                    }
                }
            }
            waits
        });
        let mut next = 0u32;
        while next < COUNT {
            match recv(receiver.as_fd(), LARGEST) {
                Ok(Some((bytes, fds))) => {
                    assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()), next, "in order");
                    assert_eq!(bytes.len(), 4 + (next as usize * 7919) % (LARGEST - 4), "whole");
                    assert!(bytes[4..].iter().all(|&b| b == (next % 251) as u8), "its own bytes");
                    assert_eq!(fds.len(), usize::from(next.is_multiple_of(7)), "its own descriptor, packet {next}");
                    next += 1;
                }
                Ok(None) => panic!("closed before packet {next}"),
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let mut set = [rustix::event::PollFd::new(&receiver, rustix::event::PollFlags::IN)];
                    rustix::event::poll(&mut set, None).unwrap();
                }
                Err(e) => panic!("receive {next}: {e}"),
            }
        }
        assert!(writer.join().unwrap() > 0, "the reader never fell behind: no full buffer was met");
    }

    /// The largest packets, each with a descriptor, between packets of
    /// every size without one, against a reader that falls behind: the
    /// send waits for room for the descriptor's control data too, so none
    /// is written in part.
    #[test]
    fn the_largest_packets_with_descriptors_cross_whole() {
        const COUNT: u32 = 4_000;
        let (sender, receiver) = pair().unwrap();
        let (marker, _other) = rustix::pipe::pipe().unwrap();
        let writer = std::thread::spawn(move || {
            for i in 0..COUNT {
                let largest = i % 2 == 1;
                let mut bytes = vec![(i % 251) as u8; if largest { LARGEST } else { 4 + (i as usize * 7919) % (LARGEST - 4) }];
                bytes[..4].copy_from_slice(&i.to_le_bytes());
                while let Err(e) = send(sender.as_fd(), &bytes, largest.then(|| marker.as_fd())) {
                    assert_eq!(e.kind(), io::ErrorKind::WouldBlock, "send {i}: {e}");
                    let mut set = [rustix::event::PollFd::new(&sender, rustix::event::PollFlags::OUT)];
                    rustix::event::poll(&mut set, None).unwrap();
                }
            }
        });
        for next in 0..COUNT {
            if next % 3 == 0 { std::thread::sleep(std::time::Duration::from_micros(50)); }
            let (bytes, fds) = loop {
                match recv(receiver.as_fd(), LARGEST) {
                    Ok(Some(packet)) => break packet,
                    Ok(None) => panic!("closed before packet {next}"),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                        let mut set = [rustix::event::PollFd::new(&receiver, rustix::event::PollFlags::IN)];
                        rustix::event::poll(&mut set, None).unwrap();
                    }
                    Err(e) => panic!("receive {next}: {e}"),
                }
            };
            assert_eq!(u32::from_le_bytes(bytes[..4].try_into().unwrap()), next, "in order");
            if next % 2 == 1 { assert_eq!((bytes.len(), fds.len()), (LARGEST, 1), "packet {next} whole, with its descriptor"); }
        }
        writer.join().unwrap();
    }

    /// A packet past the largest is refused before it is sent; one past the
    /// reader's buffer is read whole and refused, and the next still comes.
    #[test]
    fn oversized_packets_are_refused_and_the_stream_stays_in_step() {
        let (a, b) = pair().unwrap();
        assert_eq!(send(a.as_fd(), &[0; LARGEST + 1], None).unwrap_err().kind(), io::ErrorKind::InvalidInput);
        send(a.as_fd(), &[1; 100], None).unwrap();
        send(a.as_fd(), b"next", None).unwrap();
        assert!(recv(b.as_fd(), 99).unwrap_err().to_string().contains("larger than its buffer"));
        assert_eq!(recv(b.as_fd(), 99).unwrap().unwrap().0, b"next");
        drop(a);
        assert!(recv(b.as_fd(), 99).unwrap().is_none(), "then the close");
    }

    /// Descriptors past a packet's own are refused and closed, not kept.
    #[test]
    fn a_packet_with_too_many_descriptors_is_refused_and_they_are_closed() {
        let (a, b) = pair().unwrap();
        let (marker, _peer) = std::os::unix::net::UnixStream::pair().unwrap();
        let before = open_copies(&marker);
        let fds = vec![marker.as_fd(); PACKET_FDS + 1];
        let mut space = vec![MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(PACKET_FDS + 1))];
        let mut control = SendAncillaryBuffer::new(&mut space);
        assert!(control.push(SendAncillaryMessage::ScmRights(&fds)));
        let packet = [4u8, 0, 0, 0, b'x', b'y', b'z', b'w'];
        rustix::net::sendmsg(&a, &[io::IoSlice::new(&packet)], &mut control, SendFlags::empty()).unwrap();
        send(a.as_fd(), b"next", None).unwrap();
        assert!(recv(b.as_fd(), 99).unwrap_err().to_string().contains("more descriptors"));
        assert_eq!(open_copies(&marker), before, "none of them stays open");
        assert_eq!(recv(b.as_fd(), 99).unwrap().unwrap().0, b"next");
    }

    /// How many of this process's descriptors are SOCKET, by inode, so
    /// that other tests' descriptors do not count.
    fn open_copies(socket: &std::os::unix::net::UnixStream) -> usize {
        use std::os::fd::AsRawFd;
        use std::os::unix::fs::MetadataExt;
        let inode = |fd: i32| std::fs::metadata(format!("/dev/fd/{fd}")).map(|meta| meta.ino()).ok();
        let own = inode(socket.as_raw_fd());
        assert!(own.is_some());
        std::fs::read_dir("/dev/fd").unwrap()
            .filter_map(|entry| entry.ok()?.file_name().to_str()?.parse::<i32>().ok())
            .filter(|&fd| inode(fd) == own)
            .count()
    }
}
