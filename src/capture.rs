//! Qué se puede compartir y cómo se obtiene su imagen sin copiarla a la memoria del sistema.

use anyhow::{Context, Result, bail};
use windows::{
    Foundation::{Metadata::ApiInformation, TimeSpan},
    Graphics::{
        Capture::{
            Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
        },
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
        SizeInt32,
    },
    Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::{
            Direct3D11::*,
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Dxgi::{Common::*, *},
            Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
        },
        System::WinRT::{
            Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess},
            Graphics::Capture::IGraphicsCaptureItemInterop,
        },
        UI::WindowsAndMessaging::*,
    },
    core::{BOOL, HSTRING, Interface, factory, h},
};

use crate::{
    camera::Camera,
    gpu::{Gpu, Size, texture_size},
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Source {
    Monitor(isize),
    Window(isize),
    /// Una webcam, según `camera::cameras`.
    Camera(u64),
}

#[derive(Clone)]
pub struct Target {
    pub source: Source,
    pub name: String,
}

/// Pantallas y ventanas que se pueden compartir ahora mismo. Las propias quedan afuera.
pub fn targets() -> Vec<Target> {
    unsafe extern "system" fn on_monitor(monitor: HMONITOR, _: HDC, _: *mut RECT, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<(bool, Size, isize)>) };
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool() {
            let r = info.rcMonitor;
            let size = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
            out.push((info.dwFlags & MONITORINFOF_PRIMARY != 0, size, monitor.0 as isize));
        }
        true.into()
    }
    unsafe extern "system" fn on_window(window: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut Vec<Target>) };
        if let Some(name) = shareable(window) {
            out.push(Target { source: Source::Window(window.0 as isize), name });
        }
        true.into()
    }

    let mut monitors: Vec<(bool, Size, isize)> = Vec::new();
    let mut windows: Vec<Target> = Vec::new();
    unsafe {
        let _ = EnumDisplayMonitors(None, None, Some(on_monitor), LPARAM(&raw mut monitors as isize));
        let _ = EnumWindows(Some(on_window), LPARAM(&raw mut windows as isize));
    }
    monitors.sort_by_key(|(primary, ..)| !primary);
    let many = monitors.len() > 1;
    let screens = monitors.into_iter().enumerate().map(|(i, (_, (w, h), handle))| Target {
        source: Source::Monitor(handle),
        name: if many { format!("Pantalla {} ({w}×{h})", i + 1) } else { format!("Toda la pantalla ({w}×{h})") },
    });
    screens.chain(windows).collect()
}

/// Si lo que se comparte existe todavía. Una pantalla puede faltar un momento al cambiar de modo.
pub fn still_there(source: Source) -> bool {
    match source {
        Source::Monitor(_) | Source::Camera(_) => true,
        Source::Window(window) => unsafe { IsWindow(Some(HWND(window as _))) }.as_bool(),
    }
}

/// El programa dueño de una ventana, para capturar su sonido.
pub fn process_of(source: Source) -> Option<u32> {
    let Source::Window(window) = source else { return None };
    unsafe extern "system" fn on_child(child: HWND, out: LPARAM) -> BOOL {
        let out = unsafe { &mut *(out.0 as *mut (u32, u32)) };
        unsafe { GetWindowThreadProcessId(child, Some(&mut out.1)) };
        // Las apps de la Tienda viven dentro de una ventana de otro proceso: vale el de adentro.
        (out.1 == out.0).into()
    }
    let mut processes = (0, 0);
    unsafe {
        GetWindowThreadProcessId(HWND(window as _), Some(&mut processes.0));
        processes.1 = processes.0;
        let mut class = [0u16; 64];
        let length = GetClassNameW(HWND(window as _), &mut class) as usize;
        if String::from_utf16_lossy(&class[..length]) == "ApplicationFrameWindow" {
            let _ = EnumChildWindows(Some(HWND(window as _)), Some(on_child), LPARAM(&raw mut processes as isize));
        }
    }
    (processes.1 != 0).then_some(processes.1)
}

fn shareable(window: HWND) -> Option<String> {
    unsafe {
        let mut process = 0;
        GetWindowThreadProcessId(window, Some(&mut process));
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32;
        // Las apps de la Tienda suspendidas figuran visibles pero están "tapadas".
        let mut cloaked = 0u32;
        let _ = DwmGetWindowAttribute(window, DWMWA_CLOAKED, (&raw mut cloaked).cast(), 4);
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || process == std::process::id()
            // Docks, barras y superposiciones de otros programas.
            || style & (WS_EX_TOOLWINDOW.0 | WS_EX_NOACTIVATE.0) != 0
            || cloaked != 0
        {
            return None;
        }
        let mut text = [0u16; 256];
        let len = GetWindowTextW(window, &mut text);
        let title = String::from_utf16_lossy(&text[..len as usize]).trim().to_owned();
        (!title.is_empty()).then_some(title)
    }
}

pub struct Frame {
    pub texture: ID3D11Texture2D,
    /// Parte de la textura que tiene imagen.
    pub visible: Size,
    /// Mientras exista, Windows no reutiliza la textura.
    _keep: Option<Direct3D11CaptureFrame>,
}

pub enum Capture {
    Graphics(Graphics),
    Duplication(Box<Duplication>),
    Camera(Camera),
}

impl Capture {
    pub fn start(source: Source) -> Result<(Gpu, Self)> {
        // Windows 10 dibuja un borde amarillo que esta API no deja quitar: ahí las pantallas
        // completas se duplican por DXGI, que no lo tiene.
        match source {
            Source::Camera(id) => {
                let gpu = Gpu::for_video()?;
                Ok((gpu.clone(), Self::Camera(Camera::start(gpu, id))))
            }
            Source::Monitor(monitor) if !can_hide_border() => {
                let (gpu, output) = Gpu::for_monitor(HMONITOR(monitor as _))?;
                let duplication = Duplication::new(&gpu, output)?;
                Ok((gpu, Self::Duplication(Box::new(duplication))))
            }
            _ => {
                let gpu = Gpu::for_video()?;
                let graphics = Graphics::new(&gpu, source)?;
                Ok((gpu, Self::Graphics(graphics)))
            }
        }
    }

    /// La imagen más nueva, o `None` si no cambió nada.
    pub fn latest(&mut self) -> Result<Option<Frame>> {
        match self {
            Self::Graphics(capture) => capture.latest(),
            Self::Duplication(capture) => capture.latest(),
            Self::Camera(camera) => {
                Ok(camera.latest()?.map(|(texture, visible)| Frame { texture, visible, _keep: None }))
            }
        }
    }
}

fn has(property: &HSTRING) -> bool {
    let session = h!("Windows.Graphics.Capture.GraphicsCaptureSession");
    ApiInformation::IsPropertyPresent(session, property).unwrap_or(false)
}

fn can_hide_border() -> bool {
    #[cfg(test)]
    if tests::LIKE_WINDOWS_10.load(std::sync::atomic::Ordering::Relaxed) {
        return false;
    }
    has(h!("IsBorderRequired"))
}

/// Windows Graphics Capture: ventanas, y pantallas en Windows 11.
pub struct Graphics {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    device: IDirect3DDevice,
    size: SizeInt32,
    window: Option<HWND>,
}

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;

impl Graphics {
    fn new(gpu: &Gpu, source: Source) -> Result<Self> {
        unsafe {
            let interop = factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>()?;
            let (item, window): (GraphicsCaptureItem, _) = match source {
                Source::Monitor(monitor) => (interop.CreateForMonitor(HMONITOR(monitor as _))?, None),
                Source::Window(window) => {
                    let window = HWND(window as _);
                    (interop.CreateForWindow(window)?, Some(window))
                }
                Source::Camera(_) => bail!("una cámara no es una ventana"),
            };
            let dxgi: IDXGIDevice = gpu.device.cast()?;
            let device: IDirect3DDevice = CreateDirect3D11DeviceFromDXGIDevice(&dxgi)?.cast()?;
            let size = item.Size()?;
            let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, FORMAT, 2, size)?;
            let session = pool.CreateCaptureSession(&item)?;
            if can_hide_border() {
                session.SetIsBorderRequired(false)?;
            }
            if has(h!("MinUpdateInterval")) {
                // Sin esto, en monitores de más de 60 Hz llegan menos de 60 cuadros parejos.
                session.SetMinUpdateInterval(TimeSpan { Duration: 10_000 })?;
            }
            session.StartCapture()?;
            Ok(Self { pool, session, device, size, window })
        }
    }

    fn latest(&mut self) -> Result<Option<Frame>> {
        if self.window.is_some_and(|w| !unsafe { IsWindow(Some(w)) }.as_bool()) {
            bail!("la ventana compartida se cerró");
        }
        let mut newest = None;
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            newest = Some(frame);
        }
        let Some(frame) = newest else { return Ok(None) };
        let content = frame.ContentSize()?;
        let access: IDirect3DDxgiInterfaceAccess = frame.Surface()?.cast()?;
        let texture: ID3D11Texture2D = unsafe { access.GetInterface()? };
        let (w, h) = texture_size(&texture);
        let visible = (w.min(content.Width.max(1) as u32), h.min(content.Height.max(1) as u32));
        if content != self.size && content.Width > 0 && content.Height > 0 {
            // Cambió de tamaño: esta sale recortada y las siguientes, completas.
            self.pool.Recreate(&self.device, FORMAT, 2, content)?;
            self.size = content;
        }
        Ok(Some(Frame { texture, visible, _keep: Some(frame) }))
    }
}

impl Drop for Graphics {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

/// DXGI Desktop Duplication: pantallas completas en Windows 10.
// shortcut: un monitor girado sale acostado; se arregla con VideoProcessorSetStreamRotation
// cuando haya uno para probarlo.
pub struct Duplication {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    output: IDXGIOutput1,
    source: Option<IDXGIOutputDuplication>,
    /// El escritorio sin puntero, y la copia sobre la que se dibuja.
    clean: ID3D11Texture2D,
    shown: ID3D11Texture2D,
    size: Size,
    origin: POINT,
    ready: bool,
}

impl Duplication {
    fn new(gpu: &Gpu, output: IDXGIOutput1) -> Result<Self> {
        let r = unsafe { output.GetDesc()? }.DesktopCoordinates;
        let size = ((r.right - r.left) as u32, (r.bottom - r.top) as u32);
        let texture = |misc| {
            let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
            gpu.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, bind, misc)
        };
        Ok(Self {
            source: Some(unsafe { output.DuplicateOutput(&gpu.device) }.context("duplicar la pantalla")?),
            clean: texture(D3D11_RESOURCE_MISC_FLAG(0))?,
            shown: texture(D3D11_RESOURCE_MISC_GDI_COMPATIBLE)?,
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            output,
            size,
            origin: POINT { x: r.left, y: r.top },
            ready: false,
        })
    }

    fn latest(&mut self) -> Result<Option<Frame>> {
        unsafe {
            let Some(source) = &self.source else {
                // Se pierde al cambiar de modo de video o al pedir permisos de administrador.
                self.source = self.output.DuplicateOutput(&self.device).ok();
                return Ok(None);
            };
            let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
            let mut resource = None;
            match source.AcquireNextFrame(0, &mut info, &mut resource) {
                Ok(()) => {}
                Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => return Ok(None),
                Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                    self.source = None;
                    return Ok(None);
                }
                Err(e) => return Err(e.into()),
            }
            // Sin hora, solo se movió el puntero; salvo al empezar, que es la imagen inicial.
            if (info.LastPresentTime != 0 || !std::mem::replace(&mut self.ready, true))
                && let Some(resource) = resource
            {
                self.context.CopyResource(&self.clean, &resource.cast::<ID3D11Texture2D>()?);
            }
            source.ReleaseFrame()?;
            self.context.CopyResource(&self.shown, &self.clean);
            self.draw_pointer()?;
        }
        Ok(Some(Frame { texture: self.shown.clone(), visible: self.size, _keep: None }))
    }

    /// La duplicación entrega el puntero aparte; GDI sabe dibujar todas sus variantes.
    fn draw_pointer(&self) -> Result<()> {
        unsafe {
            let mut cursor = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
            if GetCursorInfo(&mut cursor).is_err() || cursor.flags != CURSOR_SHOWING {
                return Ok(());
            }
            let icon = HICON(cursor.hCursor.0);
            let mut shape = ICONINFO::default();
            GetIconInfo(icon, &mut shape)?;
            for bitmap in [shape.hbmMask, shape.hbmColor] {
                let _ = windows::Win32::Graphics::Gdi::DeleteObject(bitmap.into());
            }
            let x = cursor.ptScreenPos.x - self.origin.x - shape.xHotspot as i32;
            let y = cursor.ptScreenPos.y - self.origin.y - shape.yHotspot as i32;
            let surface: IDXGISurface1 = self.shown.cast()?;
            let dc = surface.GetDC(false)?;
            let _ = DrawIconEx(dc, x, y, icon, 0, 0, 0, None, DI_NORMAL);
            surface.ReleaseDC(None)?;
        }
        Ok(())
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::gpu::tests::pixels;
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
    use std::{sync::atomic::AtomicBool, thread, time::Duration};

    /// Obliga a usar el camino de Windows 10 en un equipo con Windows 11.
    pub static LIKE_WINDOWS_10: AtomicBool = AtomicBool::new(false);

    #[test]
    #[ignore]
    fn gpu_duplication_includes_the_pointer() {
        use windows::Win32::UI::HiDpi::*;
        let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
        let mut at = POINT::default();
        let monitor = unsafe {
            GetCursorPos(&mut at).unwrap();
            MonitorFromPoint(at, MONITOR_DEFAULTTONEAREST)
        };
        let (gpu, output) = Gpu::for_monitor(monitor).unwrap();
        let mut capture = Duplication::new(&gpu, output).unwrap();
        let mut seen = false;
        for _ in 0..200 {
            seen |= capture.latest().unwrap().is_some();
            thread::sleep(Duration::from_millis(5));
        }
        assert!(seen, "no llegó ninguna imagen");
        let mut cursor = CURSORINFO { cbSize: size_of::<CURSORINFO>() as u32, ..Default::default() };
        unsafe { GetCursorInfo(&mut cursor).unwrap() };
        let (clean, shown) = (pixels(&gpu, &capture.clean), pixels(&gpu, &capture.shown));
        assert!(clean.iter().any(|p| p & 0xFFFFFF != 0), "imagen vacía");
        let changed = clean.iter().zip(&shown).filter(|(a, b)| *a & 0xFFFFFF != *b & 0xFFFFFF).count();
        let (x, y) = (cursor.ptScreenPos.x - capture.origin.x, cursor.ptScreenPos.y - capture.origin.y);
        let here = (0..capture.size.0 as i32).contains(&x) && (0..capture.size.1 as i32).contains(&y);
        let visible = cursor.flags == CURSOR_SHOWING && here;
        eprintln!("puntero en esta pantalla: {visible} ({x}, {y}), píxeles dibujados: {changed}");
        assert!(!visible || (20..20_000).contains(&changed));
    }
}
