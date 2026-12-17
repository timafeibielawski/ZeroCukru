//! Continuous capture of one window with Windows Graphics Capture. Only that
//! window's pixels are captured, even while other windows cover it.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Foundation::TypedEventHandler;
use windows::Graphics::Capture::{
    Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{E_FAIL, HMODULE, HWND};
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Resource, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::System::WinRT::Direct3D11::{
    CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess,
};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface, Result, factory};

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const BUFFERS: i32 = 2;

/// Tightly packed BGRA pixels.
pub struct Bgra {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

pub struct WindowCapture {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    d3d: IDirect3DDevice,
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    _item: GraphicsCaptureItem,
    size: SizeInt32,
    staging: Option<(ID3D11Texture2D, u32, u32)>,
    closed: Arc<AtomicBool>,
}

impl WindowCapture {
    /// `id` is the window handle as xcap reports it (its low 32 bits).
    pub fn new(id: u32) -> Result<Self> {
        // Handles keep only 32 significant bits; widening sign-extends them.
        let hwnd = HWND(id as i32 as isize as *mut core::ffi::c_void);
        let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
        let item: GraphicsCaptureItem = unsafe { interop.CreateForWindow(hwnd)? };

        let mut device = None;
        let mut context = None;
        unsafe {
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        let (Some(device), Some(context)) = (device, context) else {
            return Err(E_FAIL.into());
        };
        let dxgi: IDXGIDevice = device.cast()?;
        let d3d: IDirect3DDevice =
            unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi)? }.cast()?;

        let size = item.Size()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d, FORMAT, BUFFERS, size)?;
        let session = pool.CreateCaptureSession(&item)?;
        // Windows 11 can hide the yellow capture border; older builds refuse.
        let _ = session.SetIsBorderRequired(false);
        let _ = session.SetIsCursorCaptureEnabled(true);

        let closed = Arc::new(AtomicBool::new(false));
        let flag = closed.clone();
        item.Closed(
            &TypedEventHandler::<GraphicsCaptureItem, IInspectable>::new(move |_, _| {
                flag.store(true, Ordering::Relaxed);
                Ok(())
            }),
        )?;
        session.StartCapture()?;
        Ok(Self {
            device,
            context,
            d3d,
            pool,
            session,
            _item: item,
            size,
            staging: None,
            closed,
        })
    }

    /// The window was closed; no more frames will come.
    pub fn is_closed(&self) -> bool {
        self.closed.load(Ordering::Relaxed)
    }

    /// The newest frame since the last call, if the window changed. Windows
    /// only delivers frames when something on the window changes, and none
    /// while it is minimized.
    pub fn latest(&mut self) -> Result<Option<Bgra>> {
        let mut newest = None;
        // TryGetNextFrame errors when no frame is waiting.
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            if let Some(old) = newest.replace(frame) {
                let _ = old.Close();
            }
        }
        let Some(frame) = newest else {
            return Ok(None);
        };
        let content = frame.ContentSize()?;
        let surface = frame.Surface()?;
        let texture: ID3D11Texture2D = unsafe {
            surface
                .cast::<IDirect3DDxgiInterfaceAccess>()?
                .GetInterface()?
        };
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        unsafe { texture.GetDesc(&mut desc) };
        let width = (content.Width.max(0) as u32).min(desc.Width);
        let height = (content.Height.max(0) as u32).min(desc.Height);
        let pixels = if width >= 2 && height >= 2 {
            Some(self.read(&texture, desc, width, height)?)
        } else {
            None
        };
        let _ = frame.Close();
        if content.Width != self.size.Width || content.Height != self.size.Height {
            // The window was resized: size the buffers to match.
            self.size = content;
            self.pool.Recreate(&self.d3d, FORMAT, BUFFERS, content)?;
        }
        Ok(pixels)
    }

    fn read(
        &mut self,
        texture: &ID3D11Texture2D,
        desc: D3D11_TEXTURE2D_DESC,
        width: u32,
        height: u32,
    ) -> Result<Bgra> {
        let staging = match &self.staging {
            Some((t, w, h)) if (*w, *h) == (width, height) => t.clone(),
            _ => {
                let mut sd = desc;
                sd.Width = width;
                sd.Height = height;
                sd.MipLevels = 1;
                sd.ArraySize = 1;
                sd.BindFlags = 0;
                sd.MiscFlags = 0;
                sd.Usage = D3D11_USAGE_STAGING;
                sd.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                let mut t = None;
                unsafe { self.device.CreateTexture2D(&sd, None, Some(&mut t))? };
                let t = t.ok_or_else(|| windows::core::Error::from(E_FAIL))?;
                self.staging = Some((t.clone(), width, height));
                t
            }
        };
        let region = D3D11_BOX {
            left: 0,
            top: 0,
            front: 0,
            right: width,
            bottom: height,
            back: 1,
        };
        let dst: ID3D11Resource = staging.cast()?;
        let src: ID3D11Resource = texture.cast()?;
        let mut data = Vec::with_capacity(width as usize * height as usize * 4);
        // SAFETY: the mapped pointer is valid for `RowPitch * height` bytes
        // until Unmap, and each row holds at least `width * 4` bytes.
        unsafe {
            self.context
                .CopySubresourceRegion(&dst, 0, 0, 0, 0, &src, 0, Some(&region));
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&dst, 0, D3D11_MAP_READ, 0, Some(&mut mapped))?;
            let base = mapped.pData as *const u8;
            for row in 0..height as usize {
                let line = std::slice::from_raw_parts(
                    base.add(row * mapped.RowPitch as usize),
                    width as usize * 4,
                );
                data.extend_from_slice(line);
            }
            self.context.Unmap(&dst, 0);
        }
        Ok(Bgra {
            width,
            height,
            data,
        })
    }
}

impl Drop for WindowCapture {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
