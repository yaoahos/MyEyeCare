//! 单实例守护：禁止多开。
//!
//! 主实例永久持有一个具名互斥体；第二实例检测到互斥体已存在后，通过命名管道
//! 通知主实例「请显示主窗口」，然后立即退出，不再初始化 gamma、托盘、全局热键。
//!
//! 关键：唤起主窗口必须由主实例自己调用 Tauri 的 window.show() 完成。
//! 不能在第二实例里用 Win32 ShowWindow 直接操作主窗口——那会绕过 Tauri 内部
//! 的可见状态，导致之后 window.hide() 与真实状态不一致，出现「点 X 关不掉」。

#[cfg(target_os = "windows")]
mod win {
    use std::ffi::{c_int, c_void, c_uchar, c_ushort};

    pub const ERROR_ALREADY_EXISTS: u32 = 183;
    pub const ERROR_PIPE_CONNECTED: u32 = 535;
    pub const INVALID_HANDLE_VALUE: *mut c_void = -1isize as *mut c_void;

    // 管道：字节模式、服务端
    pub const PIPE_TYPE_BYTE: u32 = 0x00000000;
    pub const PIPE_READMODE_BYTE: u32 = 0x00000000;
    pub const PIPE_WAIT: u32 = 0x00000000;
    pub const PIPE_UNLIMITED_INSTANCES: u32 = 255;
    pub const GENERIC_WRITE: u32 = 0x40000000;
    pub const OPEN_EXISTING: u32 = 3;
    pub const FILE_ATTRIBUTE_NORMAL: u32 = 0x80;
    pub const PIPE_ACCESS_INBOUND: u32 = 0x00000001;

    #[link(name = "kernel32")]
    extern "system" {
        pub fn CreateMutexW(attrs: *mut c_void, initial_owner: c_int, name: *const u16) -> *mut c_void;
        pub fn GetLastError() -> u32;
        pub fn CloseHandle(h: *mut c_void) -> c_int;

        pub fn CreateNamedPipeW(
            name: *const u16,
            open_mode: u32,
            pipe_mode: u32,
            max_instances: u32,
            out_buf: u32,
            in_buf: u32,
            default_timeout: u32,
            security_attrs: *mut c_void,
        ) -> *mut c_void;
        pub fn ConnectNamedPipe(h: *mut c_void, overlapped: *mut c_void) -> c_int;
        pub fn DisconnectNamedPipe(h: *mut c_void) -> c_int;
        pub fn CreateFileW(
            name: *const u16,
            desired_access: u32,
            share_mode: u32,
            security_attrs: *mut c_void,
            creation_disposition: u32,
            flags_attrs: u32,
            template: *mut c_void,
        ) -> *mut c_void;
        pub fn WriteFile(
            h: *mut c_void,
            buf: *const c_void,
            bytes_to_write: u32,
            bytes_written: *mut u32,
            overlapped: *mut c_void,
        ) -> c_int;
        pub fn ReadFile(
            h: *mut c_void,
            buf: *mut c_void,
            bytes_to_read: u32,
            bytes_read: *mut u32,
            overlapped: *mut c_void,
        ) -> c_int;
        pub fn FlushFileBuffers(h: *mut c_void) -> c_int;
    }

    #[allow(dead_code)]
    pub type Byte = c_uchar;
    #[allow(dead_code)]
    pub type UShort = c_ushort;
}

#[cfg(target_os = "windows")]
const MUTEX_NAME: &str = r"Local\MyEyeCare_SingleInstance_7f3c2a";
#[cfg(target_os = "windows")]
const PIPE_NAME: &str = r"\\.\pipe\MyEyeCare_Wake_7f3c2a";

#[cfg(target_os = "windows")]
fn wide(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// 返回 true 表示本进程是主实例、应继续启动；false 表示已有实例，调用方应立即退出。
pub fn acquire() -> bool {
    #[cfg(target_os = "windows")]
    {
        let name = wide(MUTEX_NAME);
        let handle = unsafe { win::CreateMutexW(std::ptr::null_mut(), 1, name.as_ptr()) };
        if handle.is_null() {
            // 创建失败时不阻断启动，退化为允许多开，避免 mutex 问题导致软件打不开。
            return true;
        }
        if unsafe { win::GetLastError() } == win::ERROR_ALREADY_EXISTS {
            // 已有实例：通知它显示窗口后退出本进程。
            let _ = unsafe { win::CloseHandle(handle) };
            notify_existing();
            return false;
        }
        // 裸指针句柄不关闭即永久持有到进程退出（主实例持锁）。
        true
    }
    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

/// 第二实例：连接主实例的命名管道并写一个字节作为「显示窗口」信号。
/// 主实例的管道服务器可能还没起来（启动竞态），短暂重试几次。
#[cfg(target_os = "windows")]
fn notify_existing() {
    let name = wide(PIPE_NAME);
    for _ in 0..20 {
        let h = unsafe {
            win::CreateFileW(
                name.as_ptr(),
                win::GENERIC_WRITE,
                0,
                std::ptr::null_mut(),
                win::OPEN_EXISTING,
                win::FILE_ATTRIBUTE_NORMAL,
                std::ptr::null_mut(),
            )
        };
        if h != win::INVALID_HANDLE_VALUE && !h.is_null() {
            let buf = [1u8];
            let mut written: u32 = 0;
            unsafe {
                win::WriteFile(h, buf.as_ptr() as *const std::ffi::c_void, 1, &mut written, std::ptr::null_mut());
                win::FlushFileBuffers(h);
                win::CloseHandle(h);
            }
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// 主实例：启动命名管道服务器线程。收到第二实例信号后，用 AppHandle 调 Tauri 的
/// show 显示主窗口（保证 Tauri 内部可见状态同步），而不是在此处用 Win32 ShowWindow。
#[cfg(target_os = "windows")]
pub fn start_wake_server(app: tauri::AppHandle) {
    std::thread::spawn(move || {
        let name = wide(PIPE_NAME);
        loop {
            let server = unsafe {
                win::CreateNamedPipeW(
                    name.as_ptr(),
                    win::PIPE_ACCESS_INBOUND,
                    win::PIPE_TYPE_BYTE | win::PIPE_READMODE_BYTE | win::PIPE_WAIT,
                    win::PIPE_UNLIMITED_INSTANCES,
                    0,
                    64,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if server == win::INVALID_HANDLE_VALUE || server.is_null() {
                std::thread::sleep(std::time::Duration::from_millis(200));
                continue;
            }
            let connected = unsafe { win::ConnectNamedPipe(server, std::ptr::null_mut()) };
            if connected == 0 && unsafe { win::GetLastError() } != win::ERROR_PIPE_CONNECTED {
                unsafe { win::CloseHandle(server) };
                std::thread::sleep(std::time::Duration::from_millis(50));
                continue;
            }
            // 读掉信号字节
            let mut buf = [0u8; 8];
            let mut read: u32 = 0;
            unsafe {
                win::ReadFile(server, buf.as_mut_ptr() as *mut std::ffi::c_void, 8, &mut read, std::ptr::null_mut());
                win::DisconnectNamedPipe(server);
                win::CloseHandle(server);
            }
            // 由主实例通过 Tauri 显示窗口，状态一致
            let _ = crate::show_and_clear_focus(&app);
        }
    });
}

#[cfg(not(target_os = "windows"))]
pub fn start_wake_server(_app: tauri::AppHandle) {}
