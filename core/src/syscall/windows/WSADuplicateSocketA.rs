use windows_sys::Win32::Networking::WinSock::{SOCKET, WSAPROTOCOL_INFOA};

impl_unpreemptive_syscall!(
    WSADuplicateSocketASyscall,
    WSADuplicateSocketASyscallFacade,
    RawWSADuplicateSocketASyscall,
    WSADuplicateSocketA(
        s: SOCKET,
        dwprocessid: u32,
        lpprotocolinfo: *mut WSAPROTOCOL_INFOA
    ) -> i32
);
