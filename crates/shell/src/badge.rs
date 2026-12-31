use gpui_kit::Window;

#[cfg(target_os = "linux")]
pub fn set(_: &Window, count: usize) {
    use std::{
        collections::HashMap,
        sync::{OnceLock, mpsc},
    };
    use zbus::{blocking::Connection, zvariant::Value};
    static UPDATES: OnceLock<mpsc::Sender<usize>> = OnceLock::new();
    let sender = UPDATES.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<usize>();
        std::thread::spawn(move || {
            let mut bus = None;
            for count in rx {
                let result = (|| -> zbus::Result<()> {
                    let connection = match &bus {
                        Some(c) => c,
                        None => bus.insert(Connection::session()?),
                    };
                    let properties = HashMap::from([
                        ("count", Value::I64(count as i64)),
                        ("count-visible", Value::Bool(count != 0)),
                    ]);
                    connection.emit_signal(
                        None::<&str>,
                        "/me/kenway/vekktor",
                        "com.canonical.Unity.LauncherEntry",
                        "Update",
                        &("application://vekktor.desktop", properties),
                    )
                })();
                if let Err(error) = result {
                    bus = None;
                    tracing::warn!(%error,"could not update launcher badge");
                }
            }
        });
        tx
    });
    let _ = sender.send(count);
}

#[cfg(target_os = "macos")]
pub fn set(_: &Window, count: usize) {
    use objc2_foundation::{MainThreadMarker, NSString};
    if let Some(main) = MainThreadMarker::new() {
        let label = (count > 0).then(|| NSString::from_str(&count.to_string()));
        objc2_app_kit::NSApplication::sharedApplication(main)
            .dockTile()
            .setBadgeLabel(label.as_deref());
    }
}

#[cfg(windows)]
pub fn set(window: &Window, count: usize) {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::{
        Win32::{
            Foundation::HWND,
            System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
            UI::{
                Shell::{ITaskbarList3, TaskbarList},
                WindowsAndMessaging::{HICON, IDI_INFORMATION, LoadIconW},
            },
        },
        core::HSTRING,
    };
    let Ok(handle) = HasWindowHandle::window_handle(window) else {
        return;
    };
    let RawWindowHandle::Win32(raw) = handle.as_raw() else {
        return;
    };
    // GPUI owns the HWND on this thread. LoadIconW returns a shared system icon.
    let result = (|| -> windows::core::Result<()> {
        unsafe {
            let bar: ITaskbarList3 = CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER)?;
            bar.HrInit()?;
            let icon = if count == 0 {
                HICON::default()
            } else {
                LoadIconW(None, IDI_INFORMATION)?
            };
            bar.SetOverlayIcon(
                HWND(raw.hwnd.get() as *mut _),
                icon,
                &HSTRING::from(format!("{count} requests waiting")),
            )
        }
    })();
    if let Err(error) = result {
        tracing::warn!(%error,"could not update taskbar badge");
    }
}
