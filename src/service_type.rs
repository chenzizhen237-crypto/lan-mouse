//! Asks the network to handle input like the signaling of a phone call: small,
//! irregular and urgent. That makes a difference on a wireless network, where it
//! selects the access category (WMM) and thereby how long a packet waits for its
//! turn. It is a hint which may have no effect.
//!
//! It only applies to sockets of our own, i.e. to input we send. The socket for
//! incoming connections belongs to `webrtc-util`, which does not expose it.

use tokio::net::UdpSocket;

#[cfg(target_os = "macos")]
fn set(socket: &UdpSocket) -> std::io::Result<()> {
    // <sys/socket.h>. Signaling is "low delay tolerant, low loss tolerant,
    // inelastic flow, jitter tolerant, rate is bursty but short, variable size".
    // The header warns not to use a more urgent type than what the traffic is:
    // voice has "constant packet rate" and shorter queues, which overflow.
    //
    // By default it marks packets for Wi-Fi only. The DSCP field in the IP header
    // is only set in networks the system considers to support that.
    const SO_NET_SERVICE_TYPE: libc::c_int = 0x1116;
    const NET_SERVICE_TYPE_SIG: libc::c_int = 2;
    set_option(
        socket,
        libc::SOL_SOCKET,
        SO_NET_SERVICE_TYPE,
        NET_SERVICE_TYPE_SIG,
    )
}

#[cfg(target_os = "linux")]
fn set(socket: &UdpSocket) -> std::io::Result<()> {
    // DSCP CS5, the service class for signaling in RFC 4594
    const CS5: libc::c_int = 40 << 2;
    set_option(socket, libc::IPPROTO_IP, libc::IP_TOS, CS5)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn set_option(
    socket: &UdpSocket,
    level: libc::c_int,
    name: libc::c_int,
    value: libc::c_int,
) -> std::io::Result<()> {
    use std::os::fd::AsRawFd;
    // SAFETY: the file descriptor is open and `value` is as large as we say
    let result = unsafe {
        libc::setsockopt(
            socket.as_raw_fd(),
            level,
            name,
            (&raw const value).cast(),
            size_of_val(&value) as libc::socklen_t,
        )
    };
    match result {
        0 => Ok(()),
        _ => Err(std::io::Error::last_os_error()),
    }
}

/// not implemented: Windows needs the qWAVE API for this
#[cfg(not(any(target_os = "macos", target_os = "linux")))]
fn set(_: &UdpSocket) -> std::io::Result<()> {
    Ok(())
}

/// Mark what is sent through this socket as urgent, if possible.
pub(crate) fn request_low_latency(socket: &UdpSocket) {
    if let Err(e) = set(socket) {
        log::debug!("could not set the service type of the socket: {e}");
    }
}
