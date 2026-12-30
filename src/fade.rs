//! 透明度先到位，位置和缩放继续减速。内容与玻璃使用同一对曲线，
//! 事件线程按位移曲线反算命中区域。分层窗口只挪动和调透明度。
use crate::gfx::Surface;
use crate::popup::{At, Kind};
use std::cell::{Cell, RefCell};
use std::time::Instant;
use windows::Win32::Foundation::{HWND, SIZE};
use windows::Win32::Graphics::Dwm::*;

thread_local! {
    static SPEED: Cell<f32> = const { Cell::new(0.0) };
    static GHOSTS: RefCell<Vec<Ghost>> = const { RefCell::new(Vec::new()) };
}
pub fn set(speed: f32) { SPEED.set(speed); }
pub fn on() -> bool { SPEED.get() > 0.0 }

/// 终点速度为零的三次曲线。slope 是归一化时间和距离下的初速度。
#[derive(Clone, Copy)]
pub(crate) struct Curve { pub from: f32, pub to: f32, pub seconds: f32, pub slope: f32 }

impl Curve {
    fn redirect(self, at: f32, to: f32, seconds: f32, initial: f32) -> Self {
        let (from, velocity) = self.sample(at);
        let delta = to - from;
        // 反向时沿用瞬时速度，限制刹车距离，防止冲出边界。
        let slope = if delta == 0. { 0. } else if velocity == 0. { initial } else {
            let limit = (3. * (1. - delta.abs()) / delta.abs()).min(0.45);
            (velocity * seconds / delta).clamp(-limit, 3.)
        };
        Self { from, to, seconds, slope }
    }
    fn sample(self, elapsed: f32) -> (f32, f32) {
        if elapsed >= self.seconds { return (self.to, 0.); }
        let t = elapsed / self.seconds;
        let [b, c, d] = self.terms();
        let delta = self.to - self.from;
        let value = self.from + delta * t * (b + t * (c + t * d));
        let speed = delta * (b + t * (2. * c + 3. * t * d)) / self.seconds;
        (value.clamp(0., 1.), speed)
    }
    pub fn terms(self) -> [f32; 3] { [self.slope, 3. - 2. * self.slope, self.slope - 2.] }
    fn remaining(self, elapsed: f32) -> Option<Self> {
        let (from, v) = self.sample(elapsed);
        let seconds = self.seconds - elapsed;
        let distance = self.to - from;
        if seconds < 0.001 || distance.abs() < 0.0001 { return None; }
        Some(Self { from, seconds, slope: v * seconds / distance, ..self })
    }
}

/// 初始变换，偏移为物理像素，缩放原点的补偿已计入偏移。
#[derive(Clone, Copy, Default, Debug)]
pub(crate) struct Transform { pub x: f32, pub y: f32, pub shrink: f32 }
impl Transform {
    pub fn at(self, progress: f32) -> (f32, f32, f32) {
        let rest = 1. - progress;
        (self.x * rest, self.y * rest, 1. - self.shrink * rest)
    }
}

pub struct Fade {
    curve: Curve, opacity: Curve, elapsed: f32, last: Option<Instant>,
    times: (f32, f32), from: (f32, f32), native: Option<Transform>,
}

impl Fade {
    pub fn new() -> Fade {
        let curve = Curve { from: if on() { 0. } else { 1. }, to: 1., seconds: 0.16, slope: 3. };
        Fade {
            curve, opacity: curve,
            elapsed: 0., last: None, times: (0.16, 0.13), from: (0., 0.), native: None,
        }
    }
    // 两条曲线共用时钟，只有退场时一起结束。原地淡入保持原速度。
    fn timings(&self, opening: bool, seconds: f32) -> (f32, f32, f32) {
        match (self.slides(), opening) {
            (true, true) => (2., 2.5, (seconds * 0.54).min(0.100)),
            (true, false) => (0.65, 1.2, seconds),
            (false, true) => (3., 3., seconds),
            (false, false) => (1.8, 1.8, seconds),
        }
    }
    fn opening(&mut self) {
        self.curve.seconds = self.times.0;
        let (travel, fade, seconds) = self.timings(true, self.times.0);
        self.curve.slope = travel;
        self.opacity = Curve { slope: fade, seconds, ..self.curve };
    }
    fn slides(&self) -> bool {
        self.from != (0., 0.) || self.native.is_some_and(|t| t.shrink != 0. || t.x != 0. || t.y != 0.)
    }
    /// 只在打开时选方向。尺寸异步变化时保持原来的运动轨迹。
    pub fn style(&mut self, kind: &Kind, at: At, rect: crate::gfx::R, low: bool, full: bool, surf: &Surface) {
        let vertical = match at {
            At::Above(..) => 1.,
            At::Point(_, y) if y > rect.y + rect.h / 2. => 1.,
            At::Below(_) | At::BelowRight(_) | At::Mid(_) if low => 1.,
            _ => -1.,
        };
        let edge = match at {
            At::Side(l, r, _) => (if rect.x < (l + r) / 2. { 1. } else { -1. }, 0.),
            At::Beside(_, _, right) => (if right { 1. } else { -1. }, 0.),
            _ => (0., vertical),
        };
        let (times, offset) = match kind {
            // 合成器在窗口内移动整层，位移不能超出面板的透明边距。
            Kind::Control => ((0.176, 0.124), (0., 10. * vertical)),
            Kind::Notes => ((0.188, 0.130), (if matches!(at, At::Below(_)) { -11. } else { 11. }, 0.)),
            Kind::Apps if !full => ((0.190, 0.132), (edge.0 * 8., edge.1 * 8.)),
            Kind::Menu(_) => ((0.135, 0.100), (edge.0 * 6., edge.1 * 6.)),
            Kind::Tray | Kind::Clock | Kind::Wifi | Kind::Monitor | Kind::Panel(_) =>
                ((0.170, 0.125), (edge.0 * 9., edge.1 * 9.)),
            Kind::Toast(_) => ((0.160, 0.130), match at {
                At::Corner(1) => (0., -14.), At::Corner(2) => (-14., 0.), _ => (14., 0.),
            }),
            _ => ((0.160, 0.130), (0., 0.)),
        };
        self.times = times;
        self.from = if surf.heavy() { (0., 0.) } else { offset };
        self.native = None;
        if !surf.heavy() && surf.direct() && matches!(kind, Kind::Apps | Kind::Control | Kind::Notes) {
            let (x, y, shrink) = if matches!(kind, Kind::Apps) && !full {
                let x = match at {
                    At::Above(x, _) | At::Under(x, _) | At::Below(x) | At::BelowRight(x) | At::Mid(x) => x - rect.x,
                    _ => (1. + edge.0) * rect.w * 0.5,
                };
                let y = match at { At::Beside(y, ..) => y - rect.y, _ => (1. + edge.1) * rect.h * 0.5 };
                // 围绕入口展开，大面板限制最远一边的行程。
                let k = (34. / rect.w.max(rect.h).max(1.)).min(0.045);
                (x.clamp(0., rect.w) * k, y.clamp(0., rect.h) * k, k)
            } else { (offset.0, offset.1, 0.) };
            self.native = Some(Transform { x: x * surf.scale, y: y * surf.scale, shrink });
            self.from = (0., 0.);
        }
        self.opening();
    }
    fn alpha(&self) -> f32 { self.opacity.sample(self.elapsed).0 }
    pub fn moving(&self) -> bool { self.curve.from != self.curve.to && self.elapsed < self.curve.seconds }
    pub fn gone(&self) -> bool { self.curve.to == 0. && !self.moving() }
    fn aim(&mut self, to: f32, fresh: bool) {
        if fresh {
            self.curve = Curve { from: 0., to, seconds: self.times.0, slope: 3. };
            self.opening();
        } else {
            let opening = to == 1.;
            let base = if opening { self.times.0 } else { self.times.1 };
            let distance = (to - self.curve.sample(self.elapsed).0).abs().max((to - self.alpha()).abs());
            let seconds = base * distance.sqrt().max(0.35);
            let (travel, fade, duration) = self.timings(opening, seconds);
            self.curve = self.curve.redirect(self.elapsed, to, seconds, travel);
            self.opacity = self.opacity.redirect(self.elapsed, to, duration, fade);
        }
        self.elapsed = 0.;
        self.last = None;
    }
    pub fn enter(&mut self, fresh: bool) {
        if !on() { self.snap(); }
        else if fresh || self.curve.to == 0. { self.aim(1., fresh); }
    }
    pub fn leave(&mut self) { if self.curve.to != 0. { self.aim(0., false); } }
    pub fn snap(&mut self) { self.aim(1., false); self.elapsed = self.curve.seconds; }
    /// 首绘就给出一帧反馈。首绘完成后再开始计时，排除建窗和加载图标的时间。
    pub fn prime(&mut self) {
        if self.moving() && self.curve.from == 0. && self.elapsed == 0. {
            self.go(crate::glide::first_dt() * SPEED.get().max(0.5));
        }
    }
    fn launch(&mut self, surf: &Surface) {
        if !self.moving() { return; }
        if let (Some(transform), Some(mut curve)) = (self.native, self.curve.remaining(self.elapsed)) {
            let mut opacity = self.opacity.remaining(self.elapsed).unwrap_or(Curve { from: curve.to, ..curve });
            let speed = SPEED.get().max(0.5);
            curve.seconds /= speed;
            opacity.seconds /= speed;
            if !surf.animate(curve, opacity, transform) { self.native = None; }
        }
        self.last = Some(Instant::now());
    }
    pub fn presented(&mut self, surf: &Surface) {
        if self.last.is_none() { self.launch(surf); }
    }
    pub fn step(&mut self) {
        let dt = self.last.replace(Instant::now()).map_or_else(crate::glide::first_dt, |t| t.elapsed().as_secs_f32());
        self.go(if self.native.is_some() { dt } else { dt.min(0.034) } * SPEED.get().max(0.5));
    }
    fn sync_native(&mut self) {
        if self.moving() && self.native.is_some() && self.last.is_some() { self.step(); }
    }
    fn go(&mut self, dt: f32) { self.elapsed = (self.elapsed + dt).min(self.curve.seconds); }
    fn offset(&self, progress: f32, scale: f32) -> (i32, i32) {
        let far = (1. - progress) * scale;
        ((self.from.0 * far).round() as i32, (self.from.1 * far).round() as i32)
    }
    pub fn pose(&self, scale: f32) -> (f32, i32, i32) {
        let (dx, dy) = self.offset(self.curve.sample(self.elapsed).0, scale);
        (self.alpha(), dx, dy)
    }
    pub fn apply(&self, surf: &Surface) -> f32 {
        let progress = self.curve.sample(self.elapsed).0;
        let (dx, dy) = self.offset(progress, surf.scale);
        let a = self.alpha();
        surf.pose(a, dx, dy, progress);
        a
    }
}

/// 判断两次 DWM 缩略图属性是否完全一致，一致时跳过 DwmUpdateThumbnailProperties
pub fn same_thumb_props(a: &DWM_THUMBNAIL_PROPERTIES, b: &DWM_THUMBNAIL_PROPERTIES) -> bool {
    // DWM_THUMBNAIL_PROPERTIES 为 packed(1)，先拷贝到局部变量避免未对齐引用
    let (af, ar, ao, av) = (a.dwFlags, a.rcDestination, a.opacity, a.fVisible);
    let (bf, br, bo, bv) = (b.dwFlags, b.rcDestination, b.opacity, b.fVisible);
    let (sa, sb) = (a.rcSource, b.rcSource);
    af == bf && ar == br && ao == bo && av == bv && sa == sb
}

/// 面板里的窗口缩略图：由系统直接画，不跟随面板的不透明度，要单独设
pub struct Thumb { id: isize, src: HWND, at: DWM_THUMBNAIL_PROPERTIES }
impl Thumb {
    pub fn new(id: isize, src: HWND, at: DWM_THUMBNAIL_PROPERTIES) -> Thumb { Thumb { id, src, at } }
    pub fn src(&self) -> HWND { self.src }
    pub fn query_size(&self) -> Option<SIZE> { unsafe { DwmQueryThumbnailSourceSize(self.id).ok() } }
    pub fn opacity(&mut self, opacity: u8) -> bool {
        self.update(DWM_THUMBNAIL_PROPERTIES { opacity, ..self.at })
    }
    pub fn update(&mut self, at: DWM_THUMBNAIL_PROPERTIES) -> bool {
        if same_thumb_props(&self.at, &at) { return true; }
        if unsafe { DwmUpdateThumbnailProperties(self.id, &at) }.is_ok() {
            self.at = at;
            true
        } else {
            false
        }
    }
}
impl Drop for Thumb { fn drop(&mut self) { unsafe { let _ = DwmUnregisterThumbnail(self.id); } } }

/// 已经关掉、还在淡出的面板。先取消后台缩略图请求，再销毁窗口
type KindId = std::mem::Discriminant<crate::popup::Kind>;
struct Ghost { kind: Option<KindId>, thumbs: Vec<crate::preview::Live>, surf: Surface, fade: Fade }

/// 面板要销毁了：接过它的画面继续淡出
pub fn bury(surf: &mut Surface, thumbs: &[crate::preview::Live], mut fade: Fade, kind: Option<KindId>) {
    fade.sync_native();
    if !on() || !surf.shown.get() || fade.alpha() == 0. { return; }
    // 连续切面板时至多保留一个正在退场的大交换链，不让显存随点击次数增长。
    if surf.direct() {
        let old = GHOSTS.with(|g| {
            let mut g = g.borrow_mut();
            let i = g.iter().position(|v| v.surf.direct())?;
            Some(g.remove(i))
        });
        drop(old);
    }
    let Some(surf) = surf.ghost() else { return };
    let a = fade.pose(surf.scale).0;
    let thumbs = thumbs.iter().map(|t| t.onto(surf.hwnd, a)).collect();
    fade.leave();
    fade.launch(&surf);
    GHOSTS.with(|g| g.borrow_mut().push(Ghost { kind, surf, thumbs, fade }));
}
/// 原位立即重开，继承退场层的曲线。先释放借用再销毁窗口。
pub fn resume(kind: &crate::popup::Kind, rect: (i32, i32, i32, i32), fade: &mut Fade) {
    if !on() || fade.alpha() > 0.0 { return; }
    let old = GHOSTS.with(|v| {
        let mut v = v.borrow_mut();
        let i = v.iter().rposition(|o| {
            let s = &o.surf;
            // 控制中心从同一个顶栏入口重开时，异步设备信息可能已改变面板高度。
            let same_edge = matches!(kind, Kind::Control) && s.x == rect.0 && s.w == rect.2
                && (s.y == rect.1 || s.y + s.h == rect.1 + rect.3);
            o.kind == Some(std::mem::discriminant(kind)) && (same_edge || (s.x, s.y, s.w, s.h) == rect)
        })?;
        Some(v.remove(i))
    });
    if let Some(mut old) = old {
        old.fade.sync_native();
        fade.curve = old.fade.curve;
        fade.opacity = old.fade.opacity;
        fade.elapsed = old.fade.elapsed;
        fade.enter(false);
    }
}
pub fn busy() -> bool { GHOSTS.with(|g| !g.borrow().is_empty()) }
pub fn tick() {
    // 销毁窗口会引来别的消息，放到借用结束之后
    let dead: Vec<Ghost> = GHOSTS.with(|g| {
        let mut g = g.borrow_mut();
        for x in g.iter_mut() {
            x.fade.step();
            let a = x.fade.apply(&x.surf);
            for t in &mut x.thumbs { t.fade(a); }
        }
        let (dead, live) = g.drain(..).partition(|x| x.fade.gone());
        *g = live;
        dead
    });
    drop(dead);
}
/// 退出前：不再留新的，正在淡出的马上收掉
pub fn stop() {
    set(0.0);
    let v = GHOSTS.with(|g| std::mem::take(&mut *g.borrow_mut()));
    drop(v);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn runs_in_and_back() {
        set(1.0);
        let mut f = Fade::new();
        f.from = (0.0, 10.0);
        assert_eq!(f.pose(2.0), (0.0, 0, 20));
        let mut last = f.pose(2.0);
        while f.moving() {
            f.go(0.016);
            let p = f.pose(2.0);
            assert!(p.0 >= last.0 && p.2 <= last.2);
            last = p;
        }
        assert_eq!(last, (1.0, 0, 0));
        // 打开到一半就关：从当前位置往回，不跳变
        let mut f = Fade::new();
        f.go(0.05);
        let half = f.pose(1.0);
        f.leave();
        assert!((f.pose(1.0).0 - half.0).abs() < 1e-4);
        while f.moving() { f.go(0.016); }
        assert!(f.gone() && f.pose(1.0).0 == 0.0);
        f.enter(true);
        assert!(f.moving());
        // 关掉动画：直接到位
        set(0.0);
        assert!(!Fade::new().moving());
        f.enter(true);
        assert!(!f.moving() && f.pose(1.0) == (1.0, 0, 0));
    }

    #[test]
    fn remaining_curve_matches_the_same_frame() {
        for (from, to, slope) in [(0., 1., 3.), (1., 0., 1.8), (0.6, 1., -0.4)] {
            let c = Curve { from, to, slope, seconds: 0.2 };
            let rest = c.remaining(0.016).unwrap();
            for i in 0..=20 {
                let dt = rest.seconds * i as f32 / 20.;
                let (p, v) = rest.sample(dt);
                let (want, dv) = c.sample(dt + 0.016);
                assert!((p - want).abs() < 1e-5 && (v - dv).abs() < 1e-4);
            }
        }
    }

    #[test]
    fn reveal_finishes_while_panel_is_still_travelling() {
        set(1.);
        for duration in [0.135, 0.176, 0.188, 0.190] {
            let mut f = Fade::new();
            f.from = (0., -10.);
            f.times = (duration, 0.124);
            f.opening();
            f.go(0.050);
            let (a, _, y) = f.pose(1.);
            assert!(a > 0.78 && y <= -4);
            f.go(0.051);
            let before = f.pose(1.);
            assert_eq!(before.0, 1.);
            assert!(f.moving() && before.2 < 0);
            f.leave();
            assert_eq!(f.pose(1.), before);
            f.go(0.030);
            let closing = f.pose(1.);
            assert!(closing.0 < 1.);
            f.enter(false);
            assert_eq!(f.pose(1.), closing);
            f.go(1.);
            assert_eq!(f.pose(1.), (1., 0, 0));
        }
    }

    #[test]
    fn rapid_reversals_do_not_jump_or_overshoot() {
        set(1.);
        for hz in [60., 120., 144., 240.] {
            let mut f = Fade::new();
            f.from = (20., 0.);
            f.opening();
            for i in 0..40 {
                f.go((i % 5 + 1) as f32 / hz);
                let before = f.pose(1.25);
                if i % 2 == 0 { f.leave(); } else { f.enter(false); }
                assert_eq!(before, f.pose(1.25));
                for curve in [f.curve, f.opacity] {
                    let [b, c, d] = curve.terms();
                    for j in 0..=100 {
                        let t = j as f32 / 100.;
                        let p = curve.from + (curve.to - curve.from) * t * (b + t * (c + t * d));
                        assert!((-0.00001..=1.00001).contains(&p));
                    }
                }
            }
            f.go(1.);
            assert_eq!(f.pose(1.25), (1., 0, 0));
        }
    }

    #[test]
    fn same_thumb_props_detects_changes() {
        use windows::Win32::Foundation::RECT;
        let base = DWM_THUMBNAIL_PROPERTIES {
            dwFlags: DWM_TNP_RECTDESTINATION | DWM_TNP_VISIBLE | DWM_TNP_OPACITY,
            rcDestination: RECT { left: 10, top: 20, right: 210, bottom: 140 },
            opacity: 255,
            fVisible: true.into(),
            ..Default::default()
        };
        assert!(same_thumb_props(&base, &base));
        let moved = DWM_THUMBNAIL_PROPERTIES { rcDestination: RECT { left: 11, ..base.rcDestination }, ..base };
        assert!(!same_thumb_props(&base, &moved));
        let crop = DWM_THUMBNAIL_PROPERTIES { rcSource: RECT { left: 3, ..base.rcSource }, ..base };
        assert!(!same_thumb_props(&base, &crop));
        let faded = DWM_THUMBNAIL_PROPERTIES { opacity: 128, ..base };
        assert!(!same_thumb_props(&base, &faded));
    }
}
