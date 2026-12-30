//! DWM may synchronously wait for another process. Only the worker touches
//! thumbnail handles. The UI publishes the current set, including opacity,
//! so a stalled compositor cannot accumulate work or block panel teardown.
use crate::{fade::Thumb, gfx::R, tasks::hw};
use std::collections::HashMap;
use std::sync::{atomic::{AtomicU64, Ordering}, mpsc, LazyLock, Mutex};
use windows::Win32::{Foundation::{HWND, RECT, SIZE}, Graphics::Dwm::*, UI::WindowsAndMessaging::*};

#[derive(Clone, Copy, PartialEq)]
pub enum Slot {
    Card { r: R, scale: f32, iconic: bool },
    Full { under: isize },
}

#[derive(Clone, Copy, PartialEq)]
struct Request { dst: isize, src: isize, slot: Slot, opacity: u8 }

#[derive(Default)]
struct Requests(Mutex<HashMap<u64, Request>>);
impl Requests {
    fn set(&self, id: u64, request: Option<Request>, wake: &mpsc::SyncSender<()>) {
        let mut requests = self.0.lock().unwrap();
        match request {
            Some(req) => { requests.insert(id, req); }
            None => { requests.remove(&id); }
        }
        drop(requests);
        // A queued wake already covers every mutation up to the next snapshot.
        let _ = wake.try_send(());
    }
    fn snapshot(&self) -> HashMap<u64, Request> { self.0.lock().unwrap().clone() }
    fn current(&self, id: u64) -> Option<Request> { self.0.lock().unwrap().get(&id).copied() }
}

static REQUESTS: LazyLock<Requests> = LazyLock::new(Requests::default);
static WAKE: LazyLock<mpsc::SyncSender<()>> = LazyLock::new(|| {
    let (tx, rx) = mpsc::sync_channel(1);
    if let Err(e) = std::thread::Builder::new().name("preview".into()).spawn(move || {
        let mut active = HashMap::<u64, (Request, Thumb)>::new();
        while rx.recv().is_ok() {
            let desired = REQUESTS.snapshot();
            active.retain(|id, _| desired.contains_key(id));
            for (id, request) in desired {
                if active.get(&id).is_some_and(|(old, _)| *old == request) { continue; }
                let old = active.remove(&id);
                let retry = old.is_some();
                // A restore can invalidate a native thumbnail. Re-register once.
                let pair = paint(id, old).or_else(|| if retry { paint(id, None) } else { None });
                if let Some(pair) = pair { active.insert(id, pair); }
            }
        }
    }) { crate::config::log(&format!("预览线程启动失败: {e}")); }
    tx
});

pub struct Live { id: u64, request: Request }
impl Live {
    pub fn new(dst: HWND, src: isize, slot: Slot, opacity: u8) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let live = Self { id: NEXT.fetch_add(1, Ordering::Relaxed),
            request: Request { dst: dst.0 as isize, src, slot, opacity } };
        live.publish();
        live
    }
    fn publish(&self) {
        REQUESTS.set(self.id, Some(self.request), &WAKE);
    }
    pub fn matches(&self, dst: HWND, src: isize) -> bool {
        self.request.dst == dst.0 as isize && self.request.src == src
    }
    pub fn layout(&mut self, slot: Slot, opacity: u8) {
        self.request.slot = slot;
        self.request.opacity = opacity;
        self.publish();
    }
    pub fn fade(&mut self, a: f32) {
        let opacity = (a * 255.) as u8;
        if self.request.opacity != opacity { self.layout(self.request.slot, opacity); }
    }
    pub fn onto(&self, dst: HWND, a: f32) -> Self {
        Self::new(dst, self.request.src, self.request.slot, (a * 255.) as u8)
    }
}
impl Drop for Live {
    fn drop(&mut self) {
        REQUESTS.set(self.id, None, &WAKE);
    }
}

fn fit(r: R, scale: f32, size: SIZE) -> RECT {
    let k = (r.w / size.cx as f32).min(r.h / size.cy as f32);
    let (w, h) = (size.cx as f32 * k, size.cy as f32 * k);
    let (x, y) = (r.x + (r.w - w) / 2., r.y + (r.h - h) / 2.);
    let px = |v: f32| (v * scale).round() as i32;
    RECT { left: px(x), top: px(y), right: px(x + w), bottom: px(y + h) }
}

fn paint(id: u64, old: Option<(Request, Thumb)>) -> Option<(Request, Thumb)> {
    let req = REQUESTS.current(id)?;
    let (dst, src) = (hw(req.dst), hw(req.src));
    let mut thumb = match old {
        Some((prev, mut t)) => {
            if prev.slot == req.slot && t.opacity(req.opacity) { return Some((req, t)); }
            t
        }
        None => {
            let handle = unsafe { DwmRegisterThumbnail(dst, src) }.ok()?;
            Thumb::new(handle, src, Default::default())
        }
    };
    let size = thumb.query_size()?;
    let mut show = None;
    let rect = match req.slot {
        Slot::Card { r, scale, iconic } => {
            if !crate::popup::valid_thumb_size(size.cx, size.cy, iconic) { return None; }
            fit(r, scale, size)
        }
        Slot::Full { under } => {
            let b = if unsafe { IsIconic(src) }.as_bool() {
                crate::fx::rest_box(src, None, (size.cx, size.cy))
            } else { crate::fx::frame(src) }?;
            show = Some((under, b.l as i32, b.t as i32));
            RECT { left: 0, top: 0, right: (b.r-b.l) as i32, bottom: (b.b-b.t) as i32 }
        }
    };
    // The panel may have closed or moved during a blocking DWM call.
    let latest = REQUESTS.current(id)?;
    if latest.slot != req.slot || !thumb.update(DWM_THUMBNAIL_PROPERTIES {
        dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
        rcDestination: rect, opacity: latest.opacity, fVisible: true.into(), ..Default::default()
    }) { return None; }
    if let Some((under, l, t)) = show {
        REQUESTS.current(id)?;
        unsafe { SetWindowPos(dst, Some(hw(under)), l, t, rect.right, rect.bottom,
            SWP_NOACTIVATE | SWP_SHOWWINDOW | SWP_ASYNCWINDOWPOS) }.ok()?;
    }
    Some((latest, thumb))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stalled_worker_only_sees_live_requests_and_latest_opacity() {
        let q = Requests::default();
        let mut r = Request { src: 1, dst: 2, slot: Slot::Full { under: 3 }, opacity: 0 };
        let (tx, rx) = mpsc::sync_channel(1);
        for a in 0..=255 { r.opacity = a; q.set(1, Some(r), &tx); }
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
        assert_eq!(q.snapshot().len(), 1);
        assert_eq!(q.current(1).unwrap().opacity, 255);
        q.set(1, None, &tx);
        q.set(2, Some(r), &tx);
        assert!(rx.try_recv().is_ok());
        assert!(rx.try_recv().is_err());
        assert_eq!(q.snapshot().len(), 1);
        assert!(q.current(1).is_none());
    }
    #[test]
    fn card_preserves_aspect_at_fractional_scale() {
        assert_eq!(fit(R::new(10., 10., 160., 120.), 1.5, SIZE { cx: 1920, cy: 1080 }),
            RECT { left: 15, top: 38, right: 255, bottom: 173 });
    }
}
