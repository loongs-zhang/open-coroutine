use crate::common::fd::{get_send_time_limit, is_blocking, set_blocking, set_non_blocking};
use crate::common::now;
use crate::io::EventLoops;
use crate::syscall::{reset_errno, set_errno};
use std::ffi::c_int;
use std::io::Error;
use windows_sys::Win32::Networking::WinSock::{
    QOS, SOCKADDR, SOCKET, SO_ERROR, SOL_SOCKET, WSABUF, WSAEALREADY, WSAEINPROGRESS, WSAEINTR,
    WSAETIMEDOUT, WSAEWOULDBLOCK, getpeername, getsockopt,
};

impl_unpreemptive_syscall!(
    WSAConnectSyscall,
    WSAConnectSyscallFacade,
    NioWSAConnectSyscall,
    RawWSAConnectSyscall,
    WSAConnect(
        s: SOCKET,
        name: *const SOCKADDR,
        namelen: c_int,
        lpcallerdata: *const WSABUF,
        lpcalleedata: *mut WSABUF,
        lpsqos: *const QOS,
        lpgqos: *const QOS
    ) -> c_int
);

#[repr(C)]
#[derive(Debug, Default)]
struct NioWSAConnectSyscall<I: WSAConnectSyscall> {
    inner: I,
}

impl<I: WSAConnectSyscall> WSAConnectSyscall for NioWSAConnectSyscall<I> {
    #[allow(clippy::too_many_arguments)]
    fn WSAConnect(
        &self,
        s: SOCKET,
        name: *const SOCKADDR,
        namelen: c_int,
        lpcallerdata: *const WSABUF,
        lpcalleedata: *mut WSABUF,
        lpsqos: *const QOS,
        lpgqos: *const QOS,
    ) -> c_int {
        if crate::syscall::is_bypass() {
            return self.inner.WSAConnect(
                s,
                name,
                namelen,
                lpcallerdata,
                lpcalleedata,
                lpsqos,
                lpgqos,
            );
        }
        let blocking = is_blocking(s);
        if blocking {
            set_non_blocking(s);
        }
        let start_time = now();
        let mut left_time = get_send_time_limit(s);
        let mut r = self.inner.WSAConnect(
            s,
            name,
            namelen,
            lpcallerdata,
            lpcalleedata,
            lpsqos,
            lpgqos,
        );
        while left_time > 0 {
            if r == 0 {
                reset_errno();
                break;
            }
            let errno = Error::last_os_error().raw_os_error();
            if errno == Some(WSAEINPROGRESS)
                || errno == Some(WSAEALREADY)
                || errno == Some(WSAEWOULDBLOCK)
            {
                left_time = start_time
                    .saturating_add(get_send_time_limit(s))
                    .saturating_sub(now());
                let wait_time =
                    std::time::Duration::from_nanos(left_time).min(crate::common::constants::SLICE);
                if EventLoops::wait_write_event(s.try_into().expect("overflow"), Some(wait_time))
                    .is_err()
                {
                    break;
                }
                unsafe {
                    let mut address = std::mem::zeroed();
                    let mut address_len = c_int::try_from(size_of_val(&address)).expect("overflow");
                    r = getpeername(s, &raw mut address, &raw mut address_len);
                }
                let connected = r == 0;
                let mut err = 0;
                unsafe {
                    let mut len = c_int::try_from(size_of_val(&err)).expect("overflow");
                    r = getsockopt(
                        s,
                        SOL_SOCKET,
                        SO_ERROR,
                        std::ptr::addr_of_mut!(err).cast::<u8>(),
                        &raw mut len,
                    );
                }
                if r != 0 {
                    r = -1;
                    break;
                }
                if err != 0 {
                    set_errno(err);
                    r = -1;
                    break;
                }
                if !connected {
                    set_errno(WSAEINPROGRESS.try_into().expect("overflow"));
                    r = -1;
                }
            } else if errno != Some(WSAEINTR) {
                break;
            }
        }
        if r == -1 && Error::last_os_error().raw_os_error() == Some(WSAETIMEDOUT) {
            set_errno(WSAEINPROGRESS.try_into().expect("overflow"));
        }
        if blocking {
            set_blocking(s);
        }
        r
    }
}
