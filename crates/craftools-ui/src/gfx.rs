//! 图形设备与渲染目标：进程内共享 D3D11/D2D1/DirectWrite/WIC 设备，
//! 每窗口独立预乘交换链 + WinRT Composition 视觉树（底层 HostBackdrop 实时模糊、上层 D2D 内容），
//! 另有基于 WIC 的离屏目标。
//!
//! 取舍：
//! - 共享设备避免多窗口重复创建 D3D 设备与驱动上下文；每个窗口只保留自己的交换链、
//!   目标位图与 DComp 对象，窗口销毁即释放。
//! - 交换链使用 flip-sequential + `DXGI_ALPHA_MODE_PREMULTIPLIED`，配合
//!   `WS_EX_NOREDIRECTIONBITMAP` 实现逐像素透明（探针已验证可透出 DWM 亚克力）。
//! - 离屏目标用 WIC 32bpp PBGRA + `CreateWicBitmapRenderTarget`：不创建窗口、不需要桌面会话，
//!   与窗口绘制共用同一套 D2D 绘制代码，供视觉回归与 `--render` 替代方案使用。
//! - WIC 输出是预乘 BGRA；`read_rgba` 负责转换为直通 RGBA 以保存 PNG。

use anyhow::{anyhow, Context, Result};
use windows::core::Interface;
use windows::Foundation::Numerics::Vector2;
use windows::System::DispatcherQueueController;
use windows::UI::Composition::Desktop::DesktopWindowTarget;
use windows::UI::Composition::{
    CompositionBackdropBrush, CompositionSurfaceBrush, Compositor, ContainerVisual,
    ICompositionSurface, SpriteVisual,
};
use windows::Win32::Foundation::HWND;
use windows::Win32::Graphics::Direct2D::Common::{
    D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1CreateDevice, D2D1CreateFactory, ID2D1Bitmap1, ID2D1Device, ID2D1DeviceContext, ID2D1Factory,
    ID2D1Image, ID2D1RenderTarget, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_FACTORY_TYPE_SINGLE_THREADED,
};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION,
};
use windows::Win32::Graphics::Dwm::{DwmSetWindowAttribute, DWMWA_USE_HOSTBACKDROPBRUSH};
use windows::Win32::Graphics::DirectWrite::{DWriteCreateFactory, IDWriteFactory, DWRITE_FACTORY_TYPE_SHARED};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_UNKNOWN, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{
    CreateDXGIFactory2, IDXGIDevice, IDXGIFactory2, IDXGISurface, IDXGISwapChain1, DXGI_CREATE_FACTORY_FLAGS,
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG, DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
    DXGI_USAGE_RENDER_TARGET_OUTPUT,
};
use windows::Win32::Graphics::Imaging::{
    CLSID_WICImagingFactory, GUID_WICPixelFormat32bppPBGRA, IWICBitmap, IWICImagingFactory,
    WICBitmapCacheOnLoad, WICBitmapLockWrite,
};
use windows::Win32::System::Com::{CoCreateInstance, CoInitializeEx, CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED};
use windows::Win32::System::WinRT::Composition::{ICompositorDesktopInterop, ICompositorInterop};
use windows::Win32::System::WinRT::{
    CreateDispatcherQueueController, DispatcherQueueOptions, DQTAT_COM_NONE, DQTYPE_THREAD_CURRENT,
};

use std::cell::{Cell, RefCell};

use crate::color::Color;

thread_local! {
    /// 每个窗口线程只做一次 COM 初始化：隐藏后重建 GfxDevice 时不再重复递增公寓计数。
    static COM_INITIALIZED: Cell<bool> = const { Cell::new(false) };
}

fn ensure_com_initialized() {
    COM_INITIALIZED.with(|initialized| {
        if !initialized.get() {
            // WIC 激活需要 COM；已是其他公寓模式（例如 WinRT MTA）时忽略 RPC_E_CHANGED_MODE。
            unsafe {
                let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            }
            initialized.set(true);
        }
    });
}

thread_local! {
    /// 每个窗口线程保留一个 DispatcherQueueController：WinRT Compositor 要求线程已初始化
    /// DispatcherQueue；驻留到线程退出避免窗口隐藏/重现时反复创建销毁调度队列。
    static DISPATCHER_QUEUE: RefCell<Option<DispatcherQueueController>> = const { RefCell::new(None) };
}

fn ensure_dispatcher_queue() -> Result<()> {
    DISPATCHER_QUEUE.with(|slot| {
        if slot.borrow().is_none() {
            let controller = unsafe {
                CreateDispatcherQueueController(DispatcherQueueOptions {
                    dwSize: std::mem::size_of::<DispatcherQueueOptions>() as u32,
                    threadType: DQTYPE_THREAD_CURRENT,
                    apartmentType: DQTAT_COM_NONE,
                })
            }
            .context("CreateDispatcherQueueController 失败")?;
            *slot.borrow_mut() = Some(controller);
        }
        Ok(())
    })
}

/// 绘制上下文：窗口与离屏目标共用；坐标单位为 DIP，`dpi` 为缩放系数（96 DPI = 1.0）。
/// `rt` 同时提供绘制、裁剪栈与变换（滚动区域、文本编辑滚动用）。
pub struct Canvas<'a> {
    pub device: &'a GfxDevice,
    pub rt: &'a ID2D1RenderTarget,
    pub width: f32,
    pub height: f32,
    pub dpi: f32,
}

impl Canvas<'_> {
    /// 物理像素宽度（用于分配按物理像素对齐的位图尺寸或调试输出）。
    pub fn width_px(&self) -> u32 {
        (self.width * self.dpi).round().max(1.0) as u32
    }

    pub fn height_px(&self) -> u32 {
        (self.height * self.dpi).round().max(1.0) as u32
    }
}

/// 进程内共享图形设备。
pub struct GfxDevice {
    // 保持 D3D11 设备存活，DXGI/D2D 设备引用其底层对象
    _d3d: ID3D11Device,
    dxgi: IDXGIDevice,
    dxgi_factory: IDXGIFactory2,
    pub d2d: ID2D1Device,
    pub d2d_factory: ID2D1Factory,
    pub dwrite: IDWriteFactory,
    wic: IWICImagingFactory,
}

impl GfxDevice {
    pub fn new() -> Result<Self> {
        ensure_com_initialized();
        let d3d = create_d3d11_device()?;
        let dxgi: IDXGIDevice = d3d.cast().context("ID3D11Device → IDXGIDevice 失败")?;
        let dxgi_factory: IDXGIFactory2 =
            unsafe { CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0)) }.context("CreateDXGIFactory2 失败")?;
        let d2d: ID2D1Device = unsafe { D2D1CreateDevice(&dxgi, None) }.context("D2D1CreateDevice 失败")?;
        let d2d_factory: ID2D1Factory = unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
            .context("D2D1CreateFactory 失败")?;
        let dwrite: IDWriteFactory =
            unsafe { DWriteCreateFactory(DWRITE_FACTORY_TYPE_SHARED) }.context("DWriteCreateFactory 失败")?;
        let wic: IWICImagingFactory = unsafe {
            CoCreateInstance(&CLSID_WICImagingFactory, None::<&windows::core::IUnknown>, CLSCTX_INPROC_SERVER)
        }
        .context("创建 WIC 工厂失败")?;
        Ok(Self { _d3d: d3d, dxgi, dxgi_factory, d2d, d2d_factory, dwrite, wic })
    }

    /// 为无边框透明窗口创建 DComp 呈现目标（宽度/高度为物理像素）。
    pub fn create_window_surface(&self, hwnd: HWND, width_px: u32, height_px: u32) -> Result<WindowSurface> {
        WindowSurface::new(self, hwnd, width_px, height_px)
    }

    /// 离屏渲染：`width_dip`×`height_dip` 逻辑尺寸 × `scale` 物理像素；闭包内使用 DIP 坐标绘制。
    pub fn render_offscreen<F>(
        &self,
        width_dip: f32,
        height_dip: f32,
        scale: f32,
        clear: Color,
        draw: F,
    ) -> Result<Offscreen>
    where
        F: FnOnce(&mut Canvas<'_>),
    {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let w_px = (width_dip * scale).round().max(1.0) as u32;
        let h_px = (height_dip * scale).round().max(1.0) as u32;
        let off = Offscreen::new(self, w_px, h_px, scale)?;
        unsafe {
            off.rt.BeginDraw();
            off.rt.Clear(Some(&clear.to_d2d_premultiplied()));
        }
        {
            let mut canvas = Canvas {
                device: self,
                rt: &off.rt,
                width: width_dip,
                height: height_dip,
                dpi: scale,
            };
            draw(&mut canvas);
        }
        unsafe { off.rt.EndDraw(None, None) }.context("离屏 EndDraw 失败")?;
        Ok(off)
    }
}

fn create_d3d11_device() -> Result<ID3D11Device> {
    let mut device: Option<ID3D11Device> = None;
    let levels = [windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_11_0];
    let mut try_driver = |driver: windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE| -> windows::core::Result<()> {
        let mut dev: Option<ID3D11Device> = None;
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                None,
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&levels),
                D3D11_SDK_VERSION,
                Some(&mut dev),
                None,
                None,
            )
        }?;
        device = dev;
        Ok(())
    };
    if try_driver(D3D_DRIVER_TYPE_HARDWARE).is_err() {
        try_driver(windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_WARP)
            .context("D3D11 设备创建失败（硬件与 WARP 均不可用）")?;
    }
    device.ok_or_else(|| anyhow!("D3D11CreateDevice 未返回设备"))
}

fn premul_bitmap_props() -> D2D1_BITMAP_PROPERTIES1 {
    D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        colorContext: std::mem::ManuallyDrop::new(None),
    }
}

/// 某窗口的 WinRT Composition 透明呈现目标（预乘 flip-sequential 交换链）。
/// 合成树自底向上：HostBackdrop 模糊层（按背景模糊/不透明度调视觉不透明度）→ D2D 内容层。
/// 使用 WinRT DesktopWindowTarget + HostBackdropBrush 而非旧 IDCompositionDevice：旧 DComp
/// 无法采样窗口背后的实时模糊，而 DWM 系统背板又固定不透明；HostBackdropBrush 在设置
/// DWMWA_USE_HOSTBACKDROPBRUSH 后可对窗口背后内容做实时模糊，并可由 SpriteVisual.Opacity
/// 连续调节显影强度，使模糊滑块 0→100% 不再出现透明到不透明的跳变。
pub struct WindowSurface {
    // 释放顺序：先释放引用目标位图与设备的接口，再释放交换链与合成对象。
    rt: ID2D1RenderTarget,
    context: ID2D1DeviceContext,
    target: Option<ID2D1Bitmap1>,
    _compositor: Compositor,
    _comp_target: DesktopWindowTarget,
    _root: ContainerVisual,
    backdrop_visual: SpriteVisual,
    _backdrop_brush: CompositionBackdropBrush,
    _content_surface: ICompositionSurface,
    _content_brush: CompositionSurfaceBrush,
    _content_visual: SpriteVisual,
    host_backdrop_supported: bool,
    swapchain: IDXGISwapChain1,
    width_px: u32,
    height_px: u32,
}

impl WindowSurface {
    fn new(device: &GfxDevice, hwnd: HWND, width_px: u32, height_px: u32) -> Result<Self> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: w,
            Height: h,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            Stereo: windows::Win32::Foundation::BOOL(0),
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            AlphaMode: windows::Win32::Graphics::Dxgi::Common::DXGI_ALPHA_MODE_PREMULTIPLIED,
            Flags: 0,
        };
        let swapchain = unsafe { device.dxgi_factory.CreateSwapChainForComposition(&device.dxgi, &desc, None) }
            .context("CreateSwapChainForComposition 失败")?;
        let context = unsafe { device.d2d.CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE) }
            .context("CreateDeviceContext 失败")?;
        let surface: IDXGISurface = unsafe { swapchain.GetBuffer(0) }.context("获取交换链后备缓冲失败")?;
        let target = unsafe { context.CreateBitmapFromDxgiSurface(&surface, Some(&premul_bitmap_props())) }
            .context("从交换链创建 D2D 目标位图失败")?;
        unsafe { context.SetTarget(&target) };
        ensure_dispatcher_queue()?;
        let host_backdrop_supported = unsafe {
            let on = 1i32;
            DwmSetWindowAttribute(
                hwnd,
                DWMWA_USE_HOSTBACKDROPBRUSH,
                &on as *const i32 as *const std::ffi::c_void,
                std::mem::size_of::<i32>() as u32,
            )
            .is_ok()
        };
        let compositor = Compositor::new().context("创建 WinRT Compositor 失败")?;
        let desktop_interop: ICompositorDesktopInterop = compositor.cast().context("获取 ICompositorDesktopInterop 失败")?;
        let comp_target = unsafe { desktop_interop.CreateDesktopWindowTarget(hwnd, true) }
            .context("CreateDesktopWindowTarget 失败")?;
        let root = compositor.CreateContainerVisual().context("CreateContainerVisual 失败")?;
        root.SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })
            .context("设置根 Visual 尺寸失败")?;
        comp_target.SetRoot(&root).context("SetRoot 失败")?;
        let backdrop_brush = compositor.CreateHostBackdropBrush().context("CreateHostBackdropBrush 失败")?;
        let backdrop_visual = compositor.CreateSpriteVisual().context("CreateSpriteVisual(backdrop) 失败")?;
        backdrop_visual
            .SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })
            .context("设置背景层尺寸失败")?;
        backdrop_visual.SetBrush(&backdrop_brush).context("设置背景层 Brush 失败")?;
        backdrop_visual.SetOpacity(0.0).context("初始化背景层不透明度失败")?;
        root.Children()
            .context("获取根 Children 失败")?
            .InsertAtTop(&backdrop_visual)
            .context("插入背景层失败")?;
        let compositor_interop: ICompositorInterop = compositor.cast().context("获取 ICompositorInterop 失败")?;
        let content_surface = unsafe { compositor_interop.CreateCompositionSurfaceForSwapChain(&swapchain) }
            .context("CreateCompositionSurfaceForSwapChain 失败")?;
        let content_brush = compositor
            .CreateSurfaceBrushWithSurface(&content_surface)
            .context("CreateSurfaceBrushWithSurface 失败")?;
        let content_visual = compositor.CreateSpriteVisual().context("CreateSpriteVisual(content) 失败")?;
        content_visual
            .SetRelativeSizeAdjustment(Vector2 { X: 1.0, Y: 1.0 })
            .context("设置内容层尺寸失败")?;
        content_visual.SetBrush(&content_brush).context("设置内容层 Brush 失败")?;
        root.Children()
            .context("获取根 Children 失败")?
            .InsertAtTop(&content_visual)
            .context("插入内容层失败")?;
        let rt: ID2D1RenderTarget = context.cast().context("ID2D1DeviceContext → ID2D1RenderTarget 失败")?;
        Ok(Self {
            rt,
            context,
            target: Some(target),
            _compositor: compositor,
            _comp_target: comp_target,
            _root: root,
            backdrop_visual,
            _backdrop_brush: backdrop_brush,
            _content_surface: content_surface,
            _content_brush: content_brush,
            _content_visual: content_visual,
            host_backdrop_supported,
            swapchain,
            width_px: w,
            height_px: h,
        })
    }

    /// 更新最底层 HostBackdrop 模糊层的视觉不透明度：不透明度与模糊偏好共同决定
    /// 实时模糊背景在着色玻璃下方的显影强度（0 为清晰着色透明，100 为完整模糊）。
    pub fn set_backdrop_tuning(&self, opacity: u8, blur: u8) -> Result<()> {
        let target = if self.host_backdrop_supported {
            crate::palette::backdrop_layer_opacity(opacity, blur)
        } else {
            0.0
        };
        self.backdrop_visual
            .SetOpacity(target.clamp(0.0, 1.0))
            .context("更新背景模糊层不透明度失败")
    }

    pub fn host_backdrop_supported(&self) -> bool {
        self.host_backdrop_supported
    }

    /// 当前最底层 HostBackdrop 视觉的合成不透明度（供窗口测试断言调参已落到该层）。
    pub fn backdrop_layer_opacity(&self) -> Result<f32> {
        self.backdrop_visual.Opacity().context("读取背景模糊层不透明度失败")
    }
    pub fn context(&self) -> &ID2D1DeviceContext {
        &self.context
    }

    pub fn render_target(&self) -> &ID2D1RenderTarget {
        &self.rt
    }

    pub fn size_px(&self) -> (u32, u32) {
        (self.width_px, self.height_px)
    }

    /// 设置逻辑 DPI（96.0 为 1.0×）；D2D 据此把 DIP 坐标映射到物理像素。
    pub fn set_dpi(&self, dpi: f32) {
        let dpi = if dpi.is_finite() && dpi > 0.0 { dpi } else { 96.0 };
        unsafe { self.context.SetDpi(dpi, dpi) };
    }

    /// 按新的物理像素尺寸重建后备缓冲与目标位图。
    pub fn resize(&mut self, width_px: u32, height_px: u32) -> Result<()> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        if w == self.width_px && h == self.height_px {
            return Ok(());
        }
        unsafe {
            self.context.SetTarget(None::<&ID2D1Image>);
            self.target = None;
            self.swapchain
                .ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, DXGI_SWAP_CHAIN_FLAG(0))
                .context("ResizeBuffers 失败")?;
            let surface: IDXGISurface = self.swapchain.GetBuffer(0).context("获取交换链后备缓冲失败")?;
            let target = self
                .context
                .CreateBitmapFromDxgiSurface(&surface, Some(&premul_bitmap_props()))
                .context("重建 D2D 目标位图失败")?;
            self.context.SetTarget(&target);
            self.target = Some(target);
        }
        self.width_px = w;
        self.height_px = h;
        Ok(())
    }

    /// 提交当前帧（同步间隔 0，降低输入延迟）。
    pub fn present(&self) -> Result<()> {
        unsafe { self.swapchain.Present(0, DXGI_PRESENT(0)) }.ok().context("Present 失败")
    }
}

/// WIC 离屏渲染目标。
///
/// 用 `ID2D1Factory::CreateWicBitmapRenderTarget` 而不是硬件 `ID2D1DeviceContext` +
/// `CreateBitmapFromWicBitmap`：后者在硬件设备上绘制调用会静默落空（EndDraw 仍返回 S_OK，
/// 但 WIC 位图保持透明）。软件 WIC 目标与窗口的 `ID2D1RenderTarget` 共用同一套绘制接口，
/// 且 `ID2D1RenderTarget` 本身支持裁剪栈与变换，无需设备上下文。
pub struct Offscreen {
    rt: ID2D1RenderTarget,
    bitmap: IWICBitmap,
    width_px: u32,
    height_px: u32,
    dpi: f32,
}

impl Offscreen {
    fn new(device: &GfxDevice, width_px: u32, height_px: u32, scale: f32) -> Result<Self> {
        let w = width_px.max(1);
        let h = height_px.max(1);
        let bitmap: IWICBitmap = unsafe {
            device.wic.CreateBitmap(w, h, &GUID_WICPixelFormat32bppPBGRA, WICBitmapCacheOnLoad)
        }
        .context("创建 WIC 位图失败")?;
        let props = windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_PROPERTIES {
            r#type: windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_TYPE_DEFAULT,
            pixelFormat: D2D1_PIXEL_FORMAT {
                format: DXGI_FORMAT_B8G8R8A8_UNORM,
                alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
            },
            dpiX: 96.0 * scale,
            dpiY: 96.0 * scale,
            usage: windows::Win32::Graphics::Direct2D::D2D1_RENDER_TARGET_USAGE_NONE,
            minLevel: windows::Win32::Graphics::Direct2D::D2D1_FEATURE_LEVEL_DEFAULT,
        };
        let rt = unsafe { device.d2d_factory.CreateWicBitmapRenderTarget(&bitmap, &props) }
            .context("CreateWicBitmapRenderTarget 失败")?;
        Ok(Self { rt, bitmap, width_px: w, height_px: h, dpi: scale })
    }

    pub fn render_target(&self) -> &ID2D1RenderTarget {
        &self.rt
    }

    pub fn size_px(&self) -> (u32, u32) {
        (self.width_px, self.height_px)
    }

    pub fn dpi_scale(&self) -> f32 {
        self.dpi
    }

    /// 读出预乘 BGRA 像素（每行 `width_px * 4` 字节，顶行优先）。
    pub fn read_premultiplied_bgra(&self) -> Result<Vec<u8>> {
        let lock = unsafe { self.bitmap.Lock(std::ptr::null(), WICBitmapLockWrite.0 as u32) }
            .context("锁定 WIC 位图失败")?;
        let stride = unsafe { lock.GetStride() }.context("读取 WIC 行距失败")? as usize;
        let mut size = 0u32;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        unsafe { lock.GetDataPointer(&mut size, &mut ptr) }.context("读取 WIC 数据指针失败")?;
        if ptr.is_null() {
            return Err(anyhow!("WIC 数据指针为空"));
        }
        let row_bytes = self.width_px as usize * 4;
        let mut out = Vec::with_capacity(row_bytes * self.height_px as usize);
        for y in 0..self.height_px as usize {
            let start = y * stride;
            if start + row_bytes > size as usize {
                return Err(anyhow!("WIC 缓冲大小不足: size={size}, need={}", start + row_bytes));
            }
            let row = unsafe { std::slice::from_raw_parts(ptr.add(start), row_bytes) };
            out.extend_from_slice(row);
        }
        Ok(out)
    }

    /// 读出直通 RGBA 像素（PNG 用）。
    pub fn read_rgba(&self) -> Result<Vec<u8>> {
        let bgra = self.read_premultiplied_bgra()?;
        let mut rgba = Vec::with_capacity(bgra.len());
        for px in bgra.chunks_exact(4) {
            let (b, g, r, a) = (px[0], px[1], px[2], px[3]);
            if a == 0 {
                rgba.extend_from_slice(&[0, 0, 0, 0]);
            } else {
                let un = |c: u8| ((c as u32 * 255 + a as u32 / 2) / a as u32).min(255) as u8;
                rgba.extend_from_slice(&[un(r), un(g), un(b), a]);
            }
        }
        Ok(rgba)
    }

    /// 保存为 RGBA PNG。
    pub fn save_png(&self, path: &std::path::Path) -> Result<()> {
        let rgba = self.read_rgba()?;
        if let Some(parent) = path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent).with_context(|| format!("创建目录失败: {}", parent.display()))?;
            }
        }
        let file = std::fs::File::create(path).with_context(|| format!("创建 PNG 失败: {}", path.display()))?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), self.width_px, self.height_px);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().context("写 PNG 头失败")?;
        writer.write_image_data(&rgba).context("写 PNG 数据失败")?;
        Ok(())
    }
}
