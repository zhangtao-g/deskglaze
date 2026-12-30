//! Some TSF providers only implement their menu commands through InitMenu.
//! Collect them on the caller's STA, then return the original (possibly zero)
//! command ID to the same provider before releasing its thread manager.
use std::sync::{Arc, Mutex};
use windows::core::{implement, w, OutRef, PCWSTR, Result};
use windows::Win32::{Foundation::*, Graphics::Gdi::HBITMAP, UI::{TextServices::*, WindowsAndMessaging::*}};

type Items = Arc<Mutex<Vec<Entry>>>;
struct Entry { id: u32, flags: u32, title: Vec<u16>, children: Option<Items> }

#[implement(ITfMenu)]
struct Menu { items: Items, depth: u8 }
impl ITfMenu_Impl for Menu_Impl {
    fn AddMenuItem(&self, id: u32, flags: u32, _: HBITMAP, _: HBITMAP, text: &PCWSTR,
        len: u32, submenu: OutRef<ITfMenu>) -> Result<()> {
        if len > 4096 || self.depth >= 16 || (len > 0 && text.is_null()) {
            return Err(E_INVALIDARG.into());
        }
        let mut title = if len == 0 { Vec::new() } else {
            unsafe { std::slice::from_raw_parts(text.0, len as usize) }.to_vec()
        };
        title.push(0);
        let children = if flags & TF_LBMENUF_SUBMENU != 0 {
            let items = Items::default();
            submenu.write(Some(Menu { items: items.clone(), depth: self.depth + 1 }.into()))?;
            Some(items)
        } else { None };
        self.items.lock().unwrap().push(Entry { id, flags, title, children });
        Ok(())
    }
}

struct Native(HMENU);
impl Drop for Native {
    fn drop(&mut self) { unsafe { let _ = DestroyMenu(self.0); } }
}
fn build(items: &Items, ids: &mut Vec<u32>) -> Result<Native> {
    let menu = Native(unsafe { CreatePopupMenu()? });
    for e in items.lock().unwrap().iter() {
        let mut flags = MF_STRING;
        if e.flags & TF_LBMENUF_GRAYED != 0 { flags |= MF_GRAYED; }
        if e.flags & (TF_LBMENUF_CHECKED | TF_LBMENUF_RADIOCHECKED) != 0 { flags |= MF_CHECKED; }
        let child = e.children.as_ref().map(|items| build(items, ids)).transpose()?;
        let id = if let Some(m) = &child {
            flags |= MF_POPUP;
            m.0.0 as usize
        } else if e.flags & TF_LBMENUF_SEPARATOR != 0 {
            flags |= MF_SEPARATOR;
            0
        } else {
            ids.push(e.id);
            ids.len()
        };
        unsafe { AppendMenuW(menu.0, flags, id, PCWSTR(e.title.as_ptr()))?; }
        // DestroyMenu on the parent now owns all attached submenus.
        std::mem::forget(child);
    }
    Ok(menu)
}

/// None means no menu was supplied. Cancelling a displayed menu is a success.
pub fn show(button: &ITfLangBarItemButton, pt: POINT) -> Option<()> {
    let items = Items::default();
    let sink: ITfMenu = Menu { items: items.clone(), depth: 0 }.into();
    unsafe { button.InitMenu(&sink).ok()?; }
    let mut ids = Vec::new();
    let menu = build(&items, &mut ids).ok()?;
    if ids.is_empty() { return None; }
    unsafe {
        // A separate owner keeps the modal menu loop on this thread. Restore
        // focus only if the user hasn't switched to another application.
        let owner = CreateWindowExW(WS_EX_TOOLWINDOW, w!("STATIC"), PCWSTR::null(), WS_POPUP,
            pt.x, pt.y, 0, 0, None, None, None, None).ok()?;
        let previous = GetForegroundWindow();
        let _ = SetForegroundWindow(owner);
        let n = TrackPopupMenuEx(menu.0, (TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON).0,
            pt.x, pt.y, owner, None).0;
        if GetForegroundWindow() == owner && !previous.0.is_null() { let _ = SetForegroundWindow(previous); }
        let _ = DestroyWindow(owner);
        if n > 0 {
            if let Some(id) = ids.get(n as usize - 1) {
                if let Err(e) = button.OnMenuSelect(*id) { crate::config::log(&format!("输入法菜单命令失败: {e}")); }
            }
        }
    }
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn repeated_menus_keep_submenus_and_zero_command_ids() {
        for _ in 0..2 {
            let items = Items::default();
            let sink: ITfMenu = Menu { items: items.clone(), depth: 0 }.into();
            let mut child = None;
            unsafe {
                let empty = HBITMAP::default();
                sink.AddMenuItem(1, TF_LBMENUF_SUBMENU, empty, empty, &[65], &mut child).unwrap();
                child.unwrap().AddMenuItem(0, TF_LBMENUF_CHECKED, empty, empty, &[66], std::ptr::null_mut()).unwrap();
                sink.AddMenuItem(2, TF_LBMENUF_SEPARATOR, empty, empty, &[], std::ptr::null_mut()).unwrap();
                sink.AddMenuItem(42, 0, empty, empty, &[67], std::ptr::null_mut()).unwrap();
            }
            let mut ids = vec![];
            let _menu = build(&items, &mut ids).unwrap();
            assert_eq!(ids, [0, 42]);
        }
    }
}
