//! Windows-only entry point. The log window is owned by the message thread,
//! so closing it does not trigger the console host's forced process shutdown.
use anyhow::{ensure, Context, Result};
use std::{
    ffi::OsStr,
    io::{self, Write},
    os::windows::ffi::OsStrExt,
    ptr::{null, null_mut},
    sync::{Mutex, OnceLock},
};
use windows_sys::{
    core::w,
    Win32::{
        Foundation::*,
        System::{
            Console::FreeConsole, LibraryLoader::GetModuleHandleW, Registry::*,
            Threading::CreateMutexW,
        },
        UI::{
            Controls::{EM_SCROLLCARET, EM_SETSEL},
            Shell::*,
            WindowsAndMessaging::*,
        },
    },
};

const CALLBACK: u32 = WM_APP + 1;
const FINISHED: u32 = WM_APP + 2;
const RUN: *const u16 = w!("Software\\Microsoft\\Windows\\CurrentVersion\\Run");
const NAME: *const u16 = w!("SiChenPanel");
const CLASS: *const u16 = w!("SiChenPanel.Tray");
static STATE: OnceLock<State> = OnceLock::new();
struct State {
    url: Vec<u16>,
    startup: Vec<u16>,
    taskbar: u32,
    icon: usize,
}
fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}
pub fn alert(message: &str) {
    unsafe {
        MessageBoxW(
            null_mut(),
            wide(message).as_ptr(),
            w!("司辰面板"),
            MB_ICONERROR,
        );
    }
}

// Limit retained log text even while the window is hidden. No log file is created.
#[derive(Default)]
struct Log {
    text: String,
    dirty: bool,
}
static LOG: Mutex<Log> = Mutex::new(Log {
    text: String::new(),
    dirty: false,
});
struct Writer;
impl Write for Writer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut log = LOG.lock().unwrap();
        log.text.push_str(&String::from_utf8_lossy(bytes));
        if log.text.len() > 32768 {
            let mut start = log.text.len() - 24576;
            while !log.text.is_char_boundary(start) {
                start += 1;
            }
            log.text.drain(..start);
        }
        log.dirty = true;
        Ok(bytes.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl State {
    // Never remove a different installation's entry without explicit replacement.
    fn enabled(&self) -> io::Result<bool> {
        let mut value = [0u16; 1024];
        let mut bytes = std::mem::size_of_val(&value) as u32;
        let status = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                RUN,
                NAME,
                RRF_RT_REG_SZ,
                null_mut(),
                value.as_mut_ptr().cast(),
                &mut bytes,
            )
        };
        match status {
            ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND => Ok(false),
            ERROR_SUCCESS => Ok(value[..bytes as usize / 2] == self.startup),
            err => Err(io::Error::from_raw_os_error(err as i32)),
        }
    }
    fn toggle(&self) -> Result<()> {
        let status = unsafe {
            if self.enabled()? {
                RegDeleteKeyValueW(HKEY_CURRENT_USER, RUN, NAME)
            } else {
                ensure!(
                    self.startup.len() <= 260,
                    "启动命令过长，请将程序移至较短路径"
                );
                RegSetKeyValueW(
                    HKEY_CURRENT_USER,
                    RUN,
                    NAME,
                    REG_SZ,
                    self.startup.as_ptr().cast(),
                    (self.startup.len() * 2) as u32,
                )
            }
        };
        if status != ERROR_SUCCESS {
            return Err(io::Error::from_raw_os_error(status as i32).into());
        }
        Ok(())
    }
    unsafe fn notify(&self, hwnd: HWND, op: u32) -> bool {
        let mut data = NOTIFYICONDATAW::default();
        data.cbSize = std::mem::size_of_val(&data) as u32;
        data.hWnd = hwnd;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = CALLBACK;
        data.hIcon = self.icon as HICON;
        let tip = wide("司辰面板 · 双击打开面板，右键显示菜单");
        data.szTip[..tip.len()].copy_from_slice(&tip);
        Shell_NotifyIconW(op, &data) != 0
    }
    unsafe fn open(&self, hwnd: HWND) {
        if ShellExecuteW(
            hwnd,
            w!("open"),
            self.url.as_ptr(),
            null(),
            null(),
            SW_SHOWNORMAL,
        ) as isize
            <= 32
        {
            alert("无法打开默认浏览器，请在运行日志中查看访问地址。");
        }
    }
    unsafe fn menu(&self, hwnd: HWND) {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        AppendMenuW(menu, MF_STRING, 1, w!("打开面板"));
        AppendMenuW(menu, MF_STRING, 2, w!("显示运行日志"));
        let flag = match self.enabled() {
            Ok(true) => MF_CHECKED,
            Ok(false) => 0,
            Err(_) => MF_GRAYED,
        };
        AppendMenuW(menu, MF_STRING | flag, 3, w!("开机启动（当前用户登录时）"));
        AppendMenuW(menu, MF_SEPARATOR, 0, null());
        AppendMenuW(menu, MF_STRING, 4, w!("退出司辰面板"));
        let mut point = POINT::default();
        GetCursorPos(&mut point);
        SetForegroundWindow(hwnd);
        let choice = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON,
            point.x,
            point.y,
            0,
            hwnd,
            null(),
        );
        DestroyMenu(menu);
        PostMessageW(hwnd, WM_NULL, 0, 0);
        match choice {
            1 => self.open(hwnd),
            2 => {
                ShowWindow(hwnd, SW_RESTORE);
                SetForegroundWindow(hwnd);
            }
            3 => {
                if let Err(err) = self.toggle() {
                    alert(&format!("无法修改开机启动设置：{err}"));
                }
            }
            4 => {
                PostQuitMessage(0);
            }
            _ => {}
        }
    }
}

// HWND and menu handles are used exclusively on this thread. Never unwind into Win32.
unsafe extern "system" fn procedure(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    let Some(state) = STATE.get() else {
        return DefWindowProcW(hwnd, msg, wp, lp);
    };
    match msg {
        CALLBACK => match lp as u32 {
            WM_LBUTTONDBLCLK => state.open(hwnd),
            WM_RBUTTONUP => state.menu(hwnd),
            _ => {}
        },
        WM_CLOSE => {
            ShowWindow(hwnd, SW_HIDE);
        }
        WM_SIZE if wp as u32 == SIZE_MINIMIZED => {
            ShowWindow(hwnd, SW_HIDE);
        }
        WM_SIZE => {
            MoveWindow(
                GetDlgItem(hwnd, 1),
                0,
                0,
                (lp & 65535) as i32,
                ((lp >> 16) & 65535) as i32,
                1,
            );
        }
        WM_SHOWWINDOW if wp != 0 => {
            SetTimer(hwnd, 1, 500, None);
        }
        WM_SHOWWINDOW => {
            KillTimer(hwnd, 1);
        }
        WM_TIMER => {
            let Ok(mut log) = LOG.lock() else { return 0 };
            if log.dirty {
                let text = wide(log.text.replace('\n', "\r\n"));
                log.dirty = false;
                drop(log);
                let edit = GetDlgItem(hwnd, 1);
                SetWindowTextW(edit, text.as_ptr());
                SendMessageW(edit, EM_SETSEL, text.len(), text.len() as isize);
                SendMessageW(edit, EM_SCROLLCARET, 0, 0);
            }
        }
        FINISHED => PostQuitMessage(0),
        m if m == state.taskbar && m != 0 => {
            if !state.notify(hwnd, NIM_ADD) {
                ShowWindow(hwnd, SW_RESTORE);
            }
        }
        _ => return DefWindowProcW(hwnd, msg, wp, lp),
    }
    0
}

fn serve(cli: crate::Cli, port: u16, shutdown: tokio::sync::oneshot::Receiver<()>) -> Result<()> {
    let command = crate::Commands::Daemon {
        host: "0.0.0.0".into(),
        port: Some(port),
    };
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(async {
            tokio::select! {
                result = crate::run(cli, command) => result,
                _ = shutdown => Ok(()),
            }
        })
}

pub fn start(cli: crate::Cli, silent: bool) -> Result<()> {
    let exe = std::env::current_exe()?;
    std::env::set_current_dir(exe.parent().context("程序目录不可用")?)?;
    let port = crate::port::configured_port(&cli.config)?;
    let url = format!("http://127.0.0.1:{port}/");
    let mut command = std::ffi::OsString::from("\"");
    command.push(&exe);
    command.push("\" -c \"");
    command.push(&cli.config);
    command.push("\" tray --silent");
    unsafe {
        FreeConsole();
        let lock_name = wide(format!("Local\\SiChen.Tray.{port}"));
        let lock = CreateMutexW(null(), 0, lock_name.as_ptr());
        ensure!(!lock.is_null(), "无法创建托盘互斥锁");
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let window = FindWindowW(CLASS, wide(format!("司辰面板 · {url}")).as_ptr());
            if !window.is_null() && !silent {
                ShowWindow(window, SW_RESTORE);
                SetForegroundWindow(window);
            }
            CloseHandle(lock);
            return Ok(());
        }
        let instance = GetModuleHandleW(null());
        let icon = clock_icon(instance);
        let state = STATE.get_or_init(|| State {
            url: wide(&url),
            startup: wide(command),
            taskbar: RegisterWindowMessageW(w!("TaskbarCreated")),
            icon: icon as usize,
        });
        let class = WNDCLASSW {
            lpfnWndProc: Some(procedure),
            hInstance: instance,
            hIcon: icon,
            lpszClassName: CLASS,
            hCursor: LoadCursorW(null_mut(), IDC_ARROW),
            ..Default::default()
        };
        ensure!(RegisterClassW(&class) != 0, "无法注册托盘窗口");
        let hwnd = CreateWindowExW(
            0,
            CLASS,
            wide(format!("司辰面板 · {url}")).as_ptr(),
            WS_OVERLAPPEDWINDOW,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            800,
            440,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        ensure!(!hwnd.is_null(), "无法创建托盘窗口");
        let mut rect = RECT::default();
        GetClientRect(hwnd, &mut rect);
        let edit = CreateWindowExW(
            0,
            w!("EDIT"),
            null(),
            WS_CHILD
                | WS_VISIBLE
                | WS_VSCROLL
                | (ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32,
            0,
            0,
            rect.right,
            rect.bottom,
            hwnd,
            1 as HMENU,
            instance,
            null(),
        );
        ensure!(!edit.is_null(), "无法创建运行日志窗口");
        // Explorer may still be starting during user logon.
        let mut added = state.notify(hwnd, NIM_ADD);
        if silent {
            for _ in 0..10 {
                if added {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(500));
                added = state.notify(hwnd, NIM_ADD);
            }
        }
        ensure!(added, "无法创建通知区域图标，请用 daemon 命令启动");
        if !silent {
            ShowWindow(hwnd, SW_SHOW);
        }
        tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(|| Writer)
            .with_env_filter(
                tracing_subscriber::EnvFilter::try_from_default_env()
                    .unwrap_or_else(|_| "info".into()),
            )
            .init();
        writeln!(
            Writer,
            "访问 {url}，关闭窗口后继续运行，右键托盘图标可退出。"
        )?;
        let (stop, shutdown) = tokio::sync::oneshot::channel::<()>();
        let handle = hwnd as usize;
        let worker = std::thread::spawn(move || {
            let result = serve(cli, port, shutdown);
            PostMessageW(handle as HWND, FINISHED, 0, 0);
            result
        });
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        let _ = stop.send(());
        state.notify(hwnd, NIM_DELETE);
        DestroyWindow(hwnd);
        DestroyIcon(icon);
        let result = worker
            .join()
            .map_err(|_| anyhow::anyhow!("服务线程异常退出"))?;
        CloseHandle(lock);
        result
    }
}

// Blue clock, 32-bit BGRA, bottom-up scan lines.
unsafe fn clock_icon(instance: HINSTANCE) -> HICON {
    let mut pixels = [0u32; 32 * 32];
    for (i, pixel) in pixels.iter_mut().enumerate() {
        let x = (i % 32) as i32 - 16;
        let y = 15 - (i / 32) as i32;
        let r = x * x + y * y;
        if r <= 240 {
            *pixel = if (145..=190).contains(&r)
                || (x.abs() <= 1 && (-9..=1).contains(&y))
                || ((0..=7).contains(&x) && (y * 2 - x).abs() <= 2)
            {
                0xffffffff
            } else {
                0xff3259e8
            };
        }
    }
    CreateIcon(
        instance,
        32,
        32,
        1,
        32,
        [0u8; 128].as_ptr(),
        pixels.as_ptr().cast(),
    )
}
