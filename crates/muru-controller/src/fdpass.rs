//! Passing file descriptors between processes over a Unix socket with
//! SCM_RIGHTS (design specification sections 2.3 and 5.7). The daemon
//! hands listening sockets to edges this way, and takes them back from a
//! running edge when it has restarted without one.

use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;

/// Send one descriptor with a single byte of payload.
pub fn send_fd(socket: &UnixStream, fd: RawFd) -> io::Result<()> {
    let mut payload = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: payload.as_mut_ptr().cast(),
        iov_len: payload.len(),
    };
    let mut control = Control([0u8; CONTROL_LEN]);

    // SAFETY: every pointer refers to a buffer that lives for the call,
    // and the control buffer is aligned and sized for one descriptor.

    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.0.as_mut_ptr().cast();
        message.msg_controllen = control_space() as _;

        let header = libc::CMSG_FIRSTHDR(&message);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(std::mem::size_of::<RawFd>() as u32) as _;
        std::ptr::copy_nonoverlapping(&fd, libc::CMSG_DATA(header).cast::<RawFd>(), 1);

        if libc::sendmsg(socket.as_raw_fd(), &message, 0) < 0 {
            return Err(io::Error::last_os_error());
        }
    }

    Ok(())
}

/// Receive one descriptor sent with `send_fd`.
pub fn recv_fd(socket: &UnixStream) -> io::Result<OwnedFd> {
    let mut payload = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: payload.as_mut_ptr().cast(),
        iov_len: payload.len(),
    };
    let mut control = Control([0u8; CONTROL_LEN]);

    // SAFETY: as for send_fd; the descriptor read out of the control
    // message is one the kernel has just installed in this process.

    unsafe {
        let mut message: libc::msghdr = std::mem::zeroed();
        message.msg_iov = &mut iov;
        message.msg_iovlen = 1;
        message.msg_control = control.0.as_mut_ptr().cast();
        message.msg_controllen = control_space() as _;

        let received = libc::recvmsg(socket.as_raw_fd(), &mut message, 0);

        if received < 0 {
            return Err(io::Error::last_os_error());
        }

        let header = libc::CMSG_FIRSTHDR(&message);
        if header.is_null()
            || (*header).cmsg_level != libc::SOL_SOCKET
            || (*header).cmsg_type != libc::SCM_RIGHTS
        {
            return Err(io::Error::other("no descriptor was sent"));
        }
        let mut fd: RawFd = -1;
        std::ptr::copy_nonoverlapping(libc::CMSG_DATA(header).cast::<RawFd>(), &mut fd, 1);

        if fd < 0 {
            return Err(io::Error::other("an invalid descriptor was sent"));
        }

        Ok(OwnedFd::from_raw_fd(fd))
    }
}

/// Have a command's process start with `fd` open as `target`, however
/// this process has it open.
pub fn inherit_at(command: &mut std::process::Command, fd: RawFd, target: RawFd) {
    use std::os::unix::process::CommandExt as _;

    crate::host::before_fork();

    // SAFETY: dup2 and fcntl are async-signal-safe and the closure runs
    // in the child between fork and exec, touching nothing else. `dup2`
    // of a descriptor onto itself leaves its close-on-exec flag, so that
    // case clears it instead.

    unsafe {
        command.pre_exec(move || {
            let placed = if fd == target {
                libc::fcntl(fd, libc::F_SETFD, 0)
            } else {
                libc::dup2(fd, target)
            };

            if placed < 0 {
                return Err(io::Error::last_os_error());
            }

            Ok(())
        });
    }
}

/// Whether anything still holds the write end of the pipe whose read end
/// is `fd`.
pub fn has_writers(fd: RawFd) -> bool {
    // macOS reports a hang-up only to a poll that asks about reading.

    let mut polled = libc::pollfd {
        fd,
        events: libc::POLLIN,
        revents: 0,
    };

    // SAFETY: poll reads and writes the one pollfd it is given, which
    // lives for the call, and a timeout of zero returns at once.

    let ready = unsafe { libc::poll(&mut polled, 1, 0) };
    ready >= 0 && polled.revents & libc::POLLHUP == 0
}

/// Take ownership of a descriptor this process was started with.
pub fn take_inherited(fd: RawFd) -> OwnedFd {
    // SAFETY: the descriptor was placed for this process at start, and
    // nothing else in it owns it.

    unsafe { OwnedFd::from_raw_fd(fd) }
}

/// Try to take a `flock` lock on `fd` without waiting: exclusive or
/// shared. False when another open file holds a lock that conflicts.
///
/// `flock` rather than `fcntl` locks, since an `fcntl` lock is dropped
/// when the process closes any descriptor to the file, and a `flock` one
/// only when the last descriptor to its open file is closed, which the
/// kernel does however the process ends.
pub fn try_lock(fd: RawFd, exclusive: bool) -> io::Result<bool> {
    let operation = if exclusive {
        libc::LOCK_EX
    } else {
        libc::LOCK_SH
    };

    // SAFETY: flock on a descriptor the caller holds open changes only
    // the lock on its open file.

    if unsafe { libc::flock(fd, operation | libc::LOCK_NB) } == 0 {
        return Ok(true);
    }

    let error = io::Error::last_os_error();

    match error.raw_os_error() {
        Some(libc::EWOULDBLOCK) => Ok(false),
        _ => Err(error),
    }
}

/// Release a `flock` lock taken with [`try_lock`].
pub fn unlock(fd: RawFd) {
    // SAFETY: as for try_lock.

    unsafe {
        libc::flock(fd, libc::LOCK_UN);
    }
}

/// Set or clear a descriptor's close-on-exec flag.
pub fn set_close_on_exec(fd: RawFd, close: bool) -> io::Result<()> {
    let flags = if close { libc::FD_CLOEXEC } else { 0 };

    // SAFETY: fcntl F_SETFD on a descriptor the caller holds open sets
    // only its flags.

    if unsafe { libc::fcntl(fd, libc::F_SETFD, flags) } < 0 {
        return Err(io::Error::last_os_error());
    }

    Ok(())
}

/// Take ownership of a descriptor this process inherited across an exec
/// of itself, when one is open under that number; none when it is not.
pub fn adopt_inherited(fd: RawFd) -> Option<OwnedFd> {
    // SAFETY: fcntl F_GETFD only reads the descriptor's flags, failing
    // for a number that is not open.

    if fd < 0 || unsafe { libc::fcntl(fd, libc::F_GETFD) } < 0 {
        return None;
    }

    Some(take_inherited(fd))
}

/// Room for one control message carrying one descriptor.
const CONTROL_LEN: usize = 32;

/// A control buffer aligned as the kernel requires.
#[repr(C, align(8))]
struct Control([u8; CONTROL_LEN]);

/// The control message length for one descriptor.
fn control_space() -> usize {
    // SAFETY: CMSG_SPACE only computes a size.

    unsafe { libc::CMSG_SPACE(std::mem::size_of::<RawFd>() as u32) as usize }
}

#[cfg(test)]
mod tests {
    use std::io::{Read, Write};

    use super::*;

    #[test]
    fn a_descriptor_crosses_a_socket_pair() {
        let (left, right) = UnixStream::pair().unwrap();
        let (mut writer, reader) = std::os::unix::net::UnixStream::pair().unwrap();

        send_fd(&left, reader.as_raw_fd()).unwrap();
        let received = recv_fd(&right).unwrap();
        drop(reader);

        // The received descriptor is the read end of the second pair.

        writer.write_all(b"hello").unwrap();
        drop(writer);
        let mut copy = UnixStream::from(received);
        let mut text = String::new();
        copy.read_to_string(&mut text).unwrap();
        assert_eq!(text, "hello");
    }

    #[test]
    fn a_pipe_has_writers_until_its_write_end_closes() {
        use std::os::fd::AsRawFd as _;

        let (read, write) = std::io::pipe().unwrap();
        assert!(has_writers(read.as_raw_fd()));

        drop(write);
        assert!(!has_writers(read.as_raw_fd()));
    }
}
