//! 画面の取り込み（Windows.Graphics.Capture）。モニター 1 枚を、GPU のテクスチャで受け取る。

use windows::core::{Interface, Result};
use windows::Graphics::Capture::{Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::*;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;

pub struct Gpu {
    pub device: ID3D11Device,
    pub ctx: ID3D11DeviceContext,
}

impl Gpu {
    pub fn new() -> Result<Gpu> {
        unsafe {
            let (mut device, mut ctx) = (None, None);
            // BGRA は取り込みに、VIDEO は Media Foundation の変換（色の形を変える）に要る
            let flags = D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT;
            D3D11CreateDevice(None, D3D_DRIVER_TYPE_HARDWARE, HMODULE::default(), flags, None, D3D11_SDK_VERSION, Some(&mut device), None, Some(&mut ctx))?;
            let (device, ctx) = (device.unwrap(), ctx.unwrap());
            // Media Foundation が別のスレッドから同じデバイスを使う
            let mt: ID3D11Multithread = ctx.cast()?;
            let _ = mt.SetMultithreadProtected(true);
            Ok(Gpu { device, ctx })
        }
    }

    pub fn texture(&self, w: u32, h: u32, staging: bool) -> Result<ID3D11Texture2D> {
        let desc = D3D11_TEXTURE2D_DESC {
            Width: w,
            Height: h,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: if staging { D3D11_USAGE_STAGING } else { D3D11_USAGE_DEFAULT },
            BindFlags: if staging { 0 } else { (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32 },
            CPUAccessFlags: if staging { D3D11_CPU_ACCESS_READ.0 as u32 } else { 0 },
            MiscFlags: 0,
        };
        unsafe {
            let mut t = None;
            self.device.CreateTexture2D(&desc, None, Some(&mut t))?;
            Ok(t.unwrap())
        }
    }

    /// src の (x, y) から dst の大きさの分を、dst に写す
    pub fn copy_region(&self, dst: &ID3D11Texture2D, dst_sub: u32, src: &ID3D11Texture2D, x: u32, y: u32, w: u32, h: u32) {
        let b = D3D11_BOX { left: x, top: y, front: 0, right: x + w, bottom: y + h, back: 1 };
        unsafe { self.ctx.CopySubresourceRegion(dst, dst_sub, 0, 0, 0, src, 0, Some(&b)) }
    }

    /// staging のテクスチャを読む（BGRA、上の行から、すき間なし）
    pub fn read(&self, staging: &ID3D11Texture2D, w: u32, h: u32, out: &mut Vec<u8>) -> Result<()> {
        out.resize((w * h * 4) as usize, 0);
        unsafe {
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.ctx.Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            for row in 0..h as usize {
                let src = std::slice::from_raw_parts((m.pData as *const u8).add(row * m.RowPitch as usize), (w * 4) as usize);
                out[row * (w * 4) as usize..(row + 1) * (w * 4) as usize].copy_from_slice(src);
            }
            self.ctx.Unmap(staging, 0);
        }
        Ok(())
    }
}

pub struct Capture {
    pub item: GraphicsCaptureItem,
    pub pool: Direct3D11CaptureFramePool,
    pub session: GraphicsCaptureSession,
    /// 取り込む画面の大きさ（物理ピクセル）
    pub size: SizeInt32,
    /// 黄色い枠を消せたか
    pub borderless: bool,
}

impl Capture {
    pub fn new(gpu: &Gpu, monitor: isize, cursor: bool, border: bool) -> Result<Capture> {
        unsafe {
            let dxgi: IDXGIDevice = gpu.device.cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let item: GraphicsCaptureItem = interop.CreateForMonitor(HMONITOR(monitor as _))?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, size)?;
            let session = pool.CreateCaptureSession(&item)?;
            let _ = session.SetIsCursorCaptureEnabled(cursor);
            // Windows 11 から。古い Windows では失敗する（枠が出る）
            let borderless = if border { false } else { session.SetIsBorderRequired(false).is_ok() && !session.IsBorderRequired().unwrap_or(true) };
            session.StartCapture()?;
            Ok(Capture { item, pool, session, size, borderless })
        }
    }

    /// たまっているコマのうち、いちばん新しいもの。無ければ None。
    /// 返すのは（テクスチャ、コマの大きさ、取り込んだコマの数）
    pub fn latest(&self) -> Option<(ID3D11Texture2D, SizeInt32, u32)> {
        let mut last = None;
        let mut n = 0;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            n += 1;
            if let Some(old) = last.replace(frame) {
                let _ = old.Close();
            }
        }
        let frame = last?;
        let size = frame.ContentSize().ok()?;
        let tex = unsafe {
            let access: IDirect3DDxgiInterfaceAccess = frame.Surface().ok()?.cast().ok()?;
            access.GetInterface::<ID3D11Texture2D>().ok()?
        };
        // コマを閉じると、テクスチャは次のコマに使い回される。呼んだ側は、次に latest を呼ぶ前に写し終えること
        let _ = frame.Close();
        Some((tex, size, n))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// GPU の上で、BGRA（画面の色、0〜255）を NV12（BT.709、16〜235）に変える
pub struct Converter {
    vdev: ID3D11VideoDevice,
    vctx: ID3D11VideoContext,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: ID3D11VideoProcessorInputView,
}

impl Converter {
    /// src（BGRA、w x h）から変える
    pub fn new(gpu: &Gpu, src: &ID3D11Texture2D, w: u32, h: u32, fps: u32) -> Result<Converter> {
        use windows::Win32::Graphics::Dxgi::Common::DXGI_RATIONAL;
        unsafe {
            let vdev: ID3D11VideoDevice = gpu.device.cast()?;
            let vctx: ID3D11VideoContext = gpu.ctx.cast()?;
            let rate = DXGI_RATIONAL { Numerator: fps, Denominator: 1 };
            let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
                InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
                InputFrameRate: rate,
                InputWidth: w,
                InputHeight: h,
                OutputFrameRate: rate,
                OutputWidth: w,
                OutputHeight: h,
                Usage: D3D11_VIDEO_USAGE_PLAYBACK_NORMAL,
            };
            let enumerator = vdev.CreateVideoProcessorEnumerator(&desc)?;
            let processor = vdev.CreateVideoProcessor(&enumerator, 0)?;
            // 入力: RGB、0〜255（ビット 1 が 0）
            vctx.VideoProcessorSetStreamColorSpace(&processor, 0, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 });
            // 出力: BT.709（ビット 2）、16〜235（ビット 4〜5 が 1）
            vctx.VideoProcessorSetOutputColorSpace(&processor, &D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: (1 << 2) | (1 << 4) });
            vctx.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
            // ドライバーが勝手に絵を直す（ノイズを消すなど）のを止める
            vctx.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            let vd = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC { FourCC: 0, ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D, Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } } };
            let mut input = None;
            vdev.CreateVideoProcessorInputView(src, &enumerator, &vd, Some(&mut input))?;
            Ok(Converter { vdev, vctx, enumerator, processor, input: input.unwrap() })
        }
    }

    /// いまの src を、dst（NV12、同じ大きさ）に変えて書く
    pub fn convert(&self, dst: &ID3D11Texture2D) -> Result<()> {
        unsafe {
            let vd = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC { ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D, Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } } };
            let mut out = None;
            self.vdev.CreateVideoProcessorOutputView(dst, &self.enumerator, &vd, Some(&mut out))?;
            let stream = D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: std::mem::ManuallyDrop::new(Some(self.input.clone())), ..Default::default() };
            let r = self.vctx.VideoProcessorBlt(&self.processor, &out.unwrap(), 0, &[stream.clone()]);
            drop(std::mem::ManuallyDrop::into_inner(stream.pInputSurface));
            r
        }
    }
}
