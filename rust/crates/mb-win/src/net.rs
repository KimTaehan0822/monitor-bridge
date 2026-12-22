//! Socket options std does not expose.

use crate::sys::*;
use std::net::TcpStream;
use std::os::windows::io::AsRawSocket;

const SOL_SOCKET: i32 = 0xFFFF;
const SO_SNDBUF: i32 = 0x1001;

/// C# `TcpClient.SendBufferSize`: a small send buffer keeps input frames from queueing behind bulk data inside TCP.
pub fn set_send_buffer(s: &TcpStream, bytes: i32) -> bool {
    unsafe { setsockopt(s.as_raw_socket() as usize, SOL_SOCKET, SO_SNDBUF, &bytes as *const i32 as *const u8, 4) == 0 }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;

    #[link(name = "ws2_32")]
    extern "system" {
        fn getsockopt(s: usize, level: i32, name: i32, value: *mut u8, len: *mut i32) -> i32;
    }

    #[test]
    fn send_buffer_is_set() {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let s = TcpStream::connect(l.local_addr().unwrap()).unwrap();
        assert!(set_send_buffer(&s, 64 * 1024));
        let (mut v, mut len) = (0i32, 4i32);
        assert_eq!(unsafe { getsockopt(s.as_raw_socket() as usize, SOL_SOCKET, SO_SNDBUF, &mut v as *mut i32 as *mut u8, &mut len) }, 0);
        assert_eq!(v, 64 * 1024);
    }
}
