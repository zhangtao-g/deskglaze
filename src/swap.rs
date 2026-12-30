//! 直接上屏：画好的内容留在显卡里交给系统合成器，不读回内存。
//! 设置、应用、通知和控制中心共用这条路径。显卡不可用时由 Surface 回退到分层窗口。
use windows::core::{Interface, Result};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::D2D_RECT_U;
use windows::Win32::Graphics::Direct2D::{ID2D1Bitmap, ID2D1Bitmap1, ID2D1DeviceContext, D2D1_BITMAP_PROPERTIES1};
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::DirectComposition::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_PREMULTIPLIED, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::*;

pub struct Swap {
    comp: IDCompositionDevice,
    target: IDCompositionTarget,
    visual: IDCompositionVisual,
    fade: IDCompositionEffectGroup,
    alpha: f32,
    face: Option<Face>,
}
/// 双缓冲 FLIP_SEQUENTIAL。D3D11 的 0 号用于绘制，1 号保留刚提交的帧。
struct Face { dev: ID3D11Device, chain: IDXGISwapChain1, target: ID2D1Bitmap1, w: u32, h: u32 }

fn none() -> windows::core::Error { windows::core::Error::empty() }

impl Swap {
    /// 下一次 BeginDraw 前截取旧卡片。只复制卡片，不保留第三张面板纹理。
    pub fn snapshot(&self, dc: &ID2D1DeviceContext, rect: D2D_RECT_U) -> Result<ID2D1Bitmap> {
        let f = self.face.as_ref().ok_or_else(none)?;
        unsafe {
            // 1 号缓冲只读，不能作为 Direct2D 绘制目标。拷到卡片大小的只采样纹理。
            let prev = f.chain.GetBuffer::<ID3D11Texture2D>(1)?;
            let mut part = None;
            f.dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC {
                Width: rect.right - rect.left, Height: rect.bottom - rect.top, MipLevels: 1, ArraySize: 1,
                Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                BindFlags: D3D11_BIND_SHADER_RESOURCE.0 as u32, ..Default::default()
            }, None, Some(&mut part))?;
            let part = part.ok_or_else(none)?;
            let region = D3D11_BOX { left: rect.left, right: rect.right, top: rect.top, bottom: rect.bottom, front: 0, back: 1 };
            f.dev.GetImmediateContext()?.CopySubresourceRegion(&part, 0, 0, 0, 0, &prev, 0, Some(&region));
            let props = D2D1_BITMAP_PROPERTIES1 { pixelFormat: f.target.GetPixelFormat(), dpiX: 96., dpiY: 96., ..Default::default() };
            dc.CreateBitmapFromDxgiSurface(&part.cast::<IDXGISurface>()?, Some(&props))?.cast()
        }
    }
    /// 窗口要带 WS_EX_NOREDIRECTIONBITMAP
    pub fn new(hwnd: HWND, dev: &ID3D11Device) -> Result<Swap> {
        unsafe {
            let comp: IDCompositionDevice = DCompositionCreateDevice(&dev.cast::<IDXGIDevice>()?)?;
            let (target, visual, fade) = (comp.CreateTargetForHwnd(hwnd, true)?, comp.CreateVisual()?, comp.CreateEffectGroup()?);
            fade.SetOpacity2(1.0)?;
            visual.SetEffect(&fade)?;
            target.SetRoot(&visual)?;
            // 第一次绑定交换链时再和内容一起提交，避免先提交空白视觉层。
            Ok(Swap { comp, target, visual, fade, alpha: 1.0, face: None })
        }
    }
    /// 手里有没有这么大的完整画面；没有就不能只画一块
    pub fn ready(&self, dev: &ID3D11Device, w: i32, h: i32) -> bool { self.face.as_ref().is_some_and(|f| f.dev == *dev && (f.w, f.h) == (w as u32, h as u32)) }
    pub fn bind(&mut self, dev: &ID3D11Device, dc: &ID2D1DeviceContext, w: i32, h: i32, partial: bool) -> Result<()> {
        if !self.ready(dev, w, h) {
            let (w, h) = (w as u32, h as u32);
            unsafe {
                let chain = match self.face.take() {
                    Some(f) if f.dev == *dev => {
                        // ResizeBuffers 前释放旧尺寸纹理和所有指向后缓冲的 D2D 引用。
                        drop(f.target);
                        f.chain.ResizeBuffers(0, w, h, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SWAP_CHAIN_FLAG(0))?;
                        f.chain
                    }
                    _ => {
                        let f: IDXGIFactory2 = dev.cast::<IDXGIDevice>()?.GetAdapter()?.GetParent()?;
                        let c = f.CreateSwapChainForComposition(dev, &DXGI_SWAP_CHAIN_DESC1 { Width: w, Height: h, Format: DXGI_FORMAT_B8G8R8A8_UNORM, SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }, BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT, BufferCount: 2, SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, AlphaMode: DXGI_ALPHA_MODE_PREMULTIPLIED, ..Default::default() }, None)?;
                        self.visual.SetContent(&c)?;
                        self.comp.Commit()?;
                        c
                    }
                };
                let target = crate::gfx::target_bitmap(dc, &chain.GetBuffer::<ID3D11Texture2D>(0)?)?;
                self.face = Some(Face { dev: dev.clone(), chain, target, w, h });
            }
        } else if partial {
            // 仅设置页局部重绘时需要从上一帧补齐未绘制的区域。
            let f = self.face.as_ref().ok_or_else(none)?;
            unsafe {
                let prev = f.chain.GetBuffer::<ID3D11Texture2D>(1)?;
                let back = f.chain.GetBuffer::<ID3D11Texture2D>(0)?;
                dev.GetImmediateContext()?.CopyResource(&back, &prev);
            }
        }
        unsafe { dc.SetTarget(&self.face.as_ref().ok_or_else(none)?.target); }
        Ok(())
    }
    /// 整帧重绘时没有额外的纹理复制。
    pub fn present(&self) -> Result<()> {
        let f = self.face.as_ref().ok_or_else(none)?;
        unsafe {
            f.chain.Present(0, DXGI_PRESENT(0)).ok()
        }
    }
    pub fn alpha(&mut self, a: f32) {
        if std::mem::replace(&mut self.alpha, a) == a { return; }
        unsafe { let _ = self.fade.SetOpacity2(a); let _ = self.comp.Commit(); }
    }
    /// 复用现有视觉层，矩阵、透明度一次提交，不建中间画布。
    pub fn animate(&mut self, c: crate::fade::Curve, opacity: crate::fade::Curve, transform: crate::fade::Transform) -> Result<()> {
        unsafe {
            let track = |c: crate::fade::Curve, start: f32, end: f32| -> Result<IDCompositionAnimation> {
                let a = self.comp.CreateAnimation()?;
                let [b, d, e] = c.terms();
                let t = c.seconds;
                let v = (end - start) / t;
                a.AddCubic(0., start, b * v, d * v / t, e * v / (t * t))?;
                a.End(t as f64, end)?;
                Ok(a)
            };
            let (x, y, k) = transform.at(c.from);
            let (tx, ty, tk) = transform.at(c.to);
            let m = self.comp.CreateMatrixTransform()?;
            if k != tk {
                let zoom = track(c, k, tk)?;
                m.SetMatrixElement(0, 0, &zoom)?;
                m.SetMatrixElement(1, 1, &zoom)?;
            }
            if x != tx { m.SetMatrixElement(2, 0, &track(c, x, tx)?)?; }
            if y != ty { m.SetMatrixElement(2, 1, &track(c, y, ty)?)?; }
            self.visual.SetTransform(&m)?;
            self.fade.SetOpacity(&track(opacity, opacity.from, opacity.to)?)?;
            self.comp.Commit()
        }
    }
    pub fn settle(&mut self, alpha: f32) {
        unsafe {
            let _ = self.visual.SetTransform2(&windows_numerics::Matrix3x2 { M11: 1., M22: 1., ..Default::default() });
            let _ = self.fade.SetOpacity2(alpha);
            self.alpha = alpha;
            let _ = self.comp.Commit();
        }
    }
    /// 画面搬到另一个窗口上
    pub fn onto(&mut self, hwnd: HWND) -> Result<()> {
        unsafe {
            let t = self.comp.CreateTargetForHwnd(hwnd, true)?;
            self.target.SetRoot(None::<&IDCompositionVisual>)?;
            t.SetRoot(&self.visual)?;
            self.comp.Commit()?;
            self.target = t;
            // 退场层不再绘制。visual 持有最后呈现的交换链，可立即释放 D2D 目标。
            self.face = None;
        }
        Ok(())
    }
    /// 自检用：读回完整画面
    #[cfg(any(test, feature = "shot"))]
    pub fn read(&self, to: &mut [u8]) {
        let Some(f) = &self.face else { return };
        unsafe {
            let Ok(ctx) = f.dev.GetImmediateContext() else { return };
            let mut d = D3D11_TEXTURE2D_DESC::default();
            let Ok(last) = f.chain.GetBuffer::<ID3D11Texture2D>(1) else { return };
            last.GetDesc(&mut d);
            let mut back = None;
            let _ = f.dev.CreateTexture2D(&D3D11_TEXTURE2D_DESC { Usage: D3D11_USAGE_STAGING, BindFlags: 0, CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32, ..d }, None, Some(&mut back));
            let Some(back) = back else { return };
            ctx.CopyResource(&back, &last);
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            if ctx.Map(&back, 0, D3D11_MAP_READ, 0, Some(&mut m)).is_err() { return; }
            let n = f.w as usize * 4;
            for (y, row) in to.chunks_exact_mut(n).enumerate().take(f.h as usize) { row.copy_from_slice(std::slice::from_raw_parts((m.pData as *const u8).add(y * m.RowPitch as usize), n)); }
            ctx.Unmap(&back, 0);
        }
    }
}
