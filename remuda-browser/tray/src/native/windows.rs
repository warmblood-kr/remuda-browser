use super::{menu_entries, Action, Components, MenuEntry, Notice, Tray};
use std::{
    io,
    ptr::{null, null_mut},
};
use windows_sys::{
    w,
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Shell::{
                Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE, NIM_MODIFY,
                NOTIFYICONDATAW,
            },
            WindowsAndMessaging::{
                AppendMenuW, CreateIconFromResourceEx, CreatePopupMenu, CreateWindowExW,
                DefWindowProcW, DestroyIcon, DestroyMenu, DestroyWindow, DispatchMessageW,
                GetCursorPos, GetMessageW, LoadIconW, MessageBoxW, PostMessageW, RegisterClassW,
                SetForegroundWindow, SetTimer, TrackPopupMenu, UnregisterClassW, HMENU,
                IDI_APPLICATION, IDYES, MB_DEFBUTTON2, MB_ICONINFORMATION, MB_ICONWARNING, MB_OK,
                MB_YESNO, MF_POPUP, MF_SEPARATOR, MF_STRING, MSG, TPM_RETURNCMD, TPM_RIGHTBUTTON,
                WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WM_TIMER, WNDCLASSW,
            },
        },
    },
};

const ICON_EVENT: u32 = WM_APP + 1;
const MENU_ACTION: u32 = WM_APP + 2;
const SHOW_MENU: u32 = WM_APP + 3;

pub(super) fn run(tray: Tray) -> io::Result<()> {
    // SAFETY: Use a process-owned class and hidden window on this thread. The
    // class name is static, and the class is unregistered after its window ends.
    unsafe {
        let instance = GetModuleHandleW(null());
        if instance.is_null() {
            return Err(io::Error::last_os_error());
        }
        let name = w!("RemudaTrayWindow");
        let class = WNDCLASSW {
            hInstance: instance,
            lpszClassName: name,
            lpfnWndProc: Some(window_proc),
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            return Err(io::Error::last_os_error());
        }
        let window = CreateWindowExW(
            0,
            name,
            w!("Remuda"),
            0,
            0,
            0,
            0,
            0,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        let result = if window.is_null() {
            Err(io::Error::last_os_error())
        } else {
            let result = run_icon(window, &tray);
            DestroyWindow(window);
            result
        };
        UnregisterClassW(name, instance);
        result
    }
}

fn run_icon(window: HWND, tray: &Tray) -> io::Result<()> {
    // SAFETY: The caller's thread owns the window and keeps it alive throughout
    // the message loop. The icon handle lives for the process.
    unsafe {
        // The shared ICO contains a 16px image as its first entry.
        let bytes = include_bytes!("../../assets/remuda.ico");
        let length = u32::from_le_bytes(bytes[14..18].try_into().unwrap()) as usize;
        let offset = u32::from_le_bytes(bytes[18..22].try_into().unwrap()) as usize;
        let pixels = &bytes[offset..offset + length];
        let mut icon =
            CreateIconFromResourceEx(pixels.as_ptr(), length as u32, 1, 0x00030000, 0, 0, 0);
        let owned = !icon.is_null();
        if icon.is_null() {
            icon = LoadIconW(null_mut(), IDI_APPLICATION);
        }
        if icon.is_null() {
            return Err(io::Error::last_os_error());
        }
        let mut tooltip = [0; 128];
        for (slot, value) in tooltip.iter_mut().zip("Remuda".encode_utf16()) {
            *slot = value;
        }
        let data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: window,
            uID: 1,
            uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
            uCallbackMessage: ICON_EVENT,
            hIcon: icon,
            szTip: tooltip,
            ..Default::default()
        };
        if Shell_NotifyIconW(NIM_ADD, &data) == 0 {
            if owned {
                DestroyIcon(icon);
            }
            return Err(io::Error::other("cannot add the Windows notification icon"));
        }
        SetTimer(window, 1, 500, None);
        let result = run_message_loop(window, tray);
        Shell_NotifyIconW(NIM_DELETE, &data);
        if owned {
            DestroyIcon(icon);
        }
        result
    }
}

fn run_message_loop(window: HWND, tray: &Tray) -> io::Result<()> {
    // SAFETY: GetMessageW fills a writable MSG. When it succeeds, dispatch
    // messages on the thread that created the window.
    unsafe {
        let mut message = MSG::default();
        loop {
            match GetMessageW(&mut message, null_mut(), 0, 0) {
                -1 => return Err(io::Error::last_os_error()),
                0 => return Ok(()),
                _ if message.hwnd == window && message.message == MENU_ACTION => {
                    if let Some(action) = Action::from_id(message.wParam) {
                        if action == Action::Quit {
                            return Ok(());
                        }
                        tray.dispatch(action);
                    }
                }
                _ if message.hwnd == window && message.message == SHOW_MENU => {
                    show_menu(window, tray)
                }
                _ if message.hwnd == window
                    && message.message == WM_TIMER
                    && message.wParam == 1 =>
                {
                    refresh_tooltip(window);
                    tray.show_notices();
                }
                _ => {
                    DispatchMessageW(&message);
                }
            }
        }
    }
}

unsafe extern "system" fn window_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    if message == ICON_EVENT
        && matches!(lparam as u32, WM_LBUTTONUP | WM_RBUTTONUP | WM_CONTEXTMENU)
    {
        // SAFETY: Win32 invokes this procedure on the window's owner thread.
        unsafe { PostMessageW(window, SHOW_MENU, 0, 0) };
        return 0;
    }
    // SAFETY: Forward Win32's message arguments to the default procedure.
    unsafe { DefWindowProcW(window, message, wparam, lparam) }
}

fn refresh_tooltip(window: HWND) {
    let label = if super::updates_available() {
        "Remuda · Updates available"
    } else {
        "Remuda"
    };
    let mut data = NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: window,
        uID: 1,
        uFlags: NIF_TIP,
        ..Default::default()
    };
    for (slot, value) in data.szTip.iter_mut().zip(label.encode_utf16()) {
        *slot = value;
    }
    // SAFETY: This is the tray window's registered icon ID.
    unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
}

fn show_menu(window: HWND, tray: &Tray) {
    // SAFETY: Only the owning thread calls this with a live window. The popup
    // is private to this function and is destroyed after menu tracking ends.
    unsafe {
        let menu = CreatePopupMenu();
        if menu.is_null() {
            return;
        }
        let mut cursor = POINT::default();
        let ready = populate_popup(menu, tray.components());
        if ready && GetCursorPos(&mut cursor) != 0 {
            SetForegroundWindow(window);
            let action = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                cursor.x,
                cursor.y,
                0,
                window,
                null(),
            );
            // Wake the window after menu tracking so later popups can dismiss normally.
            PostMessageW(window, WM_NULL, 0, 0);
            if action > 0 {
                PostMessageW(window, MENU_ACTION, action as usize, 0);
            }
        }
        DestroyMenu(menu);
    }
}

fn populate_popup(menu: HMENU, components: Components) -> bool {
    menu_entries(components).into_iter().all(|entry| {
        // SAFETY: The caller owns the root popup. Attach each child or destroy
        // it on failure; DestroyMenu on the root also destroys attached children.
        unsafe {
            match entry {
                MenuEntry::Action(action) => append_action(menu, action),
                MenuEntry::Separator => AppendMenuW(menu, MF_SEPARATOR, 0, null()) != 0,
                MenuEntry::Submenu(label, actions) => {
                    let submenu = CreatePopupMenu();
                    if submenu.is_null() {
                        return false;
                    }
                    let ready = actions
                        .iter()
                        .copied()
                        .filter(|action| components.shows(*action))
                        .all(|action| append_action(submenu, action))
                        && AppendMenuW(menu, MF_POPUP, submenu as usize, wide(label).as_ptr()) != 0;
                    if !ready {
                        DestroyMenu(submenu);
                    }
                    ready
                }
            }
        }
    })
}

fn append_action(menu: HMENU, action: Action) -> bool {
    // SAFETY: The caller owns the popup and Win32 copies the label.
    unsafe {
        AppendMenuW(
            menu,
            MF_STRING,
            action as usize,
            wide(action.label()).as_ptr(),
        ) != 0
    }
}

fn wide(value: &str) -> Vec<u16> {
    value.encode_utf16().chain(Some(0)).collect()
}

pub(super) fn show_notice(notice: &Notice) {
    let title = wide(notice.title);
    let text = match &notice.copy {
        Some(_) => wide(&format!("{}\n\nCopy to clipboard?", notice.text)),
        None => wide(&notice.text),
    };
    let icon = if notice.warning {
        MB_ICONWARNING
    } else {
        MB_ICONINFORMATION
    };
    let buttons = if notice.copy.is_some() {
        MB_YESNO | MB_DEFBUTTON2
    } else {
        MB_OK
    };
    // SAFETY: The UTF-16 text remains valid until the dialog closes.
    let response =
        unsafe { MessageBoxW(null_mut(), text.as_ptr(), title.as_ptr(), buttons | icon) };
    if let Some(value) = notice.copy.as_ref().filter(|_| response == IDYES) {
        let _ = clipboard_win::set_clipboard_string(value);
    }
}

pub(super) fn confirm_stop(message: &str) -> bool {
    let message = wide(message);
    // SAFETY: Both strings remain valid until the dialog closes.
    unsafe {
        MessageBoxW(
            null_mut(),
            message.as_ptr(),
            w!("Stop Remuda Node"),
            MB_YESNO | MB_DEFBUTTON2 | MB_ICONWARNING,
        ) == IDYES
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetMenuItemCount, GetMenuItemID, GetMenuState, GetSubMenu, MF_BYPOSITION,
    };

    #[test]
    fn native_popup_delivers_the_same_command_ids_from_nested_entries() {
        let components = Components {
            browser: true,
            managed: true,
            node: true,
            running: true,
            login: Some(false),
            ..Components::default()
        };
        // SAFETY: The test owns the menus on this thread, and opens no windows.
        unsafe {
            let root = CreatePopupMenu();
            assert!(!root.is_null());
            assert!(populate_popup(root, components));
            let mut top = Vec::new();
            let mut nested = Vec::new();
            let mut separators = 0;
            for index in 0..GetMenuItemCount(root) {
                let child = GetSubMenu(root, index);
                if !child.is_null() {
                    for index in 0..GetMenuItemCount(child) {
                        assert!(GetSubMenu(child, index).is_null());
                        nested.push(Action::from_id(GetMenuItemID(child, index) as usize).unwrap());
                    }
                } else if GetMenuState(root, index as u32, MF_BYPOSITION) & MF_SEPARATOR != 0 {
                    separators += 1;
                } else {
                    top.push(Action::from_id(GetMenuItemID(root, index) as usize).unwrap());
                }
            }
            assert_ne!(DestroyMenu(root), 0);
            assert_eq!(separators, 3);
            assert_eq!(
                top,
                [
                    Action::Open,
                    Action::Updates,
                    Action::Connect,
                    Action::Status,
                    Action::Invite,
                    Action::UpgradeBrowser,
                    Action::Quit
                ]
            );
            assert_eq!(
                nested,
                [
                    Action::Stop,
                    Action::UpgradeNode,
                    Action::EnableLogin,
                    Action::About
                ]
            );
        }
    }
}
