//! Direct3D 11: dispositivos, conversión de color y tamaño, y texturas compartidas.

use std::sync::atomic::{AtomicU32, Ordering::Relaxed};

use anyhow::{Context, Result, anyhow};
use windows::{
    Win32::{
        Foundation::{HANDLE, HMODULE, LUID, RECT, WAIT_OBJECT_0},
        Graphics::{
            Direct3D::{
                D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_UNKNOWN, D3D_DRIVER_TYPE_WARP,
                D3D_FEATURE_LEVEL_11_0,
            },
            Direct3D11::*,
            Dxgi::{Common::*, *},
            Gdi::HMONITOR,
        },
        System::Threading::{CreateEventW, WaitForSingleObject},
    },
    core::{Interface, Owned},
};

pub type Size = (u32, u32);

#[derive(Clone)]
pub struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
}

impl Gpu {
    /// Para la ventana. Si no hay GPU dibuja por CPU: lento, pero la voz sigue funcionando.
    pub fn for_window() -> Result<Self> {
        Self::create(None, D3D_DRIVER_TYPE_HARDWARE, D3D11_CREATE_DEVICE_FLAG(0))
            .or_else(|_| Self::create(None, D3D_DRIVER_TYPE_WARP, D3D11_CREATE_DEVICE_FLAG(0)))
    }

    /// Para video, en la GPU principal: la misma de la ventana, que tiene que leer el resultado.
    pub fn for_video() -> Result<Self> {
        Self::video(None, D3D_DRIVER_TYPE_HARDWARE)
    }

    /// Para duplicar un monitor hay que estar en la GPU a la que está conectado.
    pub fn for_monitor(monitor: HMONITOR) -> Result<(Self, IDXGIOutput1)> {
        unsafe {
            let factory: IDXGIFactory1 = CreateDXGIFactory1()?;
            for a in 0.. {
                let Ok(adapter) = factory.EnumAdapters(a) else { break };
                for o in 0.. {
                    let Ok(output) = adapter.EnumOutputs(o) else { break };
                    if output.GetDesc()?.Monitor == monitor {
                        return Ok((Self::video(Some(&adapter), D3D_DRIVER_TYPE_UNKNOWN)?, output.cast()?));
                    }
                }
            }
        }
        Err(anyhow!("esa pantalla ya no está"))
    }

    fn video(adapter: Option<&IDXGIAdapter>, driver: D3D_DRIVER_TYPE) -> Result<Self> {
        let gpu = Self::create(adapter, driver, D3D11_CREATE_DEVICE_VIDEO_SUPPORT)?;
        // Media Foundation usa el dispositivo desde sus propios hilos.
        unsafe {
            let _ = gpu.device.cast::<ID3D11Multithread>()?.SetMultithreadProtected(true);
            // Con un juego ocupando la GPU, estos trabajos cortos pasan primero.
            if let Err(e) = gpu.device.cast::<IDXGIDevice>()?.SetGPUThreadPriority(7) {
                eprintln!("[video] sin prioridad de GPU: {e}");
            }
        }
        Ok(gpu)
    }

    fn create(
        adapter: Option<&IDXGIAdapter>,
        driver: D3D_DRIVER_TYPE,
        flags: D3D11_CREATE_DEVICE_FLAG,
    ) -> Result<Self> {
        let (mut device, mut context) = (None, None);
        unsafe {
            D3D11CreateDevice(
                adapter,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | flags,
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                Some(&mut context),
            )?;
        }
        Ok(Self { device: device.context("sin dispositivo")?, context: context.context("sin contexto")? })
    }

    /// Envía lo pedido y avisa cuando la GPU termine lo que es de `kind`. El procesador de video
    /// trabaja aparte: con un juego al frente termina antes, y las marcas comunes no lo esperan.
    pub fn mark(&self, kind: D3D11_CONTEXT_TYPE) -> Result<Mark> {
        unsafe {
            let event = Owned::new(CreateEventW(None, true, false, None)?);
            self.context.cast::<ID3D11DeviceContext3>()?.Flush1(kind, Some(*event));
            Ok(Mark(event))
        }
    }

    pub fn luid(&self) -> Result<LUID> {
        unsafe { Ok(self.device.cast::<IDXGIDevice>()?.GetAdapter()?.GetDesc()?.AdapterLuid) }
    }

    pub fn texture(
        &self,
        size: Size,
        format: DXGI_FORMAT,
        bind: D3D11_BIND_FLAG,
        misc: D3D11_RESOURCE_MISC_FLAG,
    ) -> Result<ID3D11Texture2D> {
        let description = D3D11_TEXTURE2D_DESC {
            Width: size.0,
            Height: size.1,
            MipLevels: 1,
            ArraySize: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind.0 as u32,
            CPUAccessFlags: 0,
            MiscFlags: misc.0 as u32,
        };
        let mut texture = None;
        unsafe { self.device.CreateTexture2D(&description, None, Some(&mut texture))? };
        texture.context("sin textura")
    }
}

pub struct Mark(Owned<HANDLE>);

impl Mark {
    pub fn reached(&self, wait_ms: u32) -> bool {
        unsafe { WaitForSingleObject(*self.0, wait_ms) == WAIT_OBJECT_0 }
    }
}

pub fn texture_size(texture: &ID3D11Texture2D) -> Size {
    let mut description = D3D11_TEXTURE2D_DESC::default();
    unsafe { texture.GetDesc(&mut description) };
    (description.Width, description.Height)
}

/// El mayor rectángulo con la proporción de `content` que entra centrado en `frame`.
fn fit(content: Size, frame: Size) -> RECT {
    let scale = (frame.0 as f32 / content.0 as f32).min(frame.1 as f32 / content.1 as f32);
    let w = ((content.0 as f32 * scale).round() as u32).clamp(1, frame.0);
    let h = ((content.1 as f32 * scale).round() as u32).clamp(1, frame.1);
    let (x, y) = ((frame.0 - w) / 2, (frame.1 - h) / 2);
    RECT { left: x as i32, top: y as i32, right: (x + w) as i32, bottom: (y + h) as i32 }
}

const RGB: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
const YUV: DXGI_COLOR_SPACE_TYPE = DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709;

/// Cambia tamaño y espacio de color con el procesador de video de la GPU.
pub struct Converter {
    device: ID3D11VideoDevice,
    context: ID3D11VideoContext1,
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    input: Size,
    output: Size,
}

impl Converter {
    pub fn to_yuv(gpu: &Gpu, input: Size, output: Size) -> Result<Self> {
        Self::new(gpu, input, output, RGB, YUV)
    }

    pub fn to_rgb(gpu: &Gpu, input: Size, output: Size) -> Result<Self> {
        Self::new(gpu, input, output, YUV, RGB)
    }

    /// Cambia el tamaño de una imagen que ya está lista para codificar.
    pub fn resize(gpu: &Gpu, input: Size, output: Size) -> Result<Self> {
        Self::new(gpu, input, output, YUV, YUV)
    }

    fn new(
        gpu: &Gpu,
        input: Size,
        output: Size,
        from: DXGI_COLOR_SPACE_TYPE,
        to: DXGI_COLOR_SPACE_TYPE,
    ) -> Result<Self> {
        let rate = DXGI_RATIONAL { Numerator: 60, Denominator: 1 };
        let content = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: input.0,
            InputHeight: input.1,
            OutputFrameRate: rate,
            OutputWidth: output.0,
            OutputHeight: output.1,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        unsafe {
            let device: ID3D11VideoDevice = gpu.device.cast()?;
            let context: ID3D11VideoContext1 = gpu.context.cast()?;
            let enumerator = device.CreateVideoProcessorEnumerator(&content)?;
            let processor = device.CreateVideoProcessor(&enumerator, 0)?;
            context.VideoProcessorSetStreamColorSpace1(&processor, 0, from);
            context.VideoProcessorSetOutputColorSpace1(&processor, to);
            // Sin "mejoras" del driver: cambian la imagen y gastan GPU.
            context.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false);
            Ok(Self { device, context, enumerator, processor, input, output })
        }
    }

    pub fn input(&self) -> Size {
        self.input
    }

    /// `visible` es la parte útil de `from`; lo que sobre en `to` queda negro.
    pub fn run(&self, from: &ID3D11Texture2D, slice: u32, visible: Size, to: &ID3D11Texture2D) -> Result<()> {
        let source = RECT { left: 0, top: 0, right: visible.0 as i32, bottom: visible.1 as i32 };
        let target = fit(visible, self.output);
        let input = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 {
                Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: slice },
            },
        };
        let output = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
            ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
            ..Default::default()
        };
        unsafe {
            let (mut from_view, mut to_view) = (None, None);
            self.device.CreateVideoProcessorInputView(from, &self.enumerator, &input, Some(&mut from_view))?;
            self.device.CreateVideoProcessorOutputView(to, &self.enumerator, &output, Some(&mut to_view))?;
            self.context.VideoProcessorSetStreamSourceRect(&self.processor, 0, true, Some(&source));
            self.context.VideoProcessorSetStreamDestRect(&self.processor, 0, true, Some(&target));
            let mut stream = D3D11_VIDEO_PROCESSOR_STREAM {
                Enable: true.into(),
                pInputSurface: std::mem::ManuallyDrop::new(from_view),
                ..Default::default()
            };
            let result = self.context.VideoProcessorBlt(
                &self.processor,
                to_view.as_ref().context("sin vista de salida")?,
                0,
                std::slice::from_ref(&stream),
            );
            std::mem::ManuallyDrop::drop(&mut stream.pInputSurface);
            result?;
        }
        Ok(())
    }
}

/// Identificador para abrir la textura desde otro dispositivo de la misma GPU.
#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub struct SharedId {
    handle: isize,
    /// Windows reutiliza los números al cerrarlos; esto distingue una textura de la siguiente.
    serial: u32,
}

impl SharedId {
    /// Una textura para que otro dispositivo la lea. Nadie espera a nadie: conviene pasar el
    /// identificador con la imagen terminada y no volver a escribirla enseguida.
    pub fn create(gpu: &Gpu, size: Size) -> Result<(ID3D11Texture2D, Self)> {
        let bind = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        let texture = gpu.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, bind, D3D11_RESOURCE_MISC_SHARED)?;
        let handle = unsafe { texture.cast::<IDXGIResource>()?.GetSharedHandle()? };
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        Ok((texture, Self { handle: handle.0 as isize, serial: SERIAL.fetch_add(1, Relaxed) }))
    }

    pub fn open(self, device: &ID3D11Device) -> Result<ID3D11Texture2D> {
        let mut texture = None;
        unsafe { device.OpenSharedResource(HANDLE(self.handle as _), &mut texture)? };
        texture.context("sin textura compartida")
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;

    pub fn pixels(gpu: &Gpu, texture: &ID3D11Texture2D) -> Vec<u32> {
        let mut description = D3D11_TEXTURE2D_DESC::default();
        unsafe {
            texture.GetDesc(&mut description);
            let staging = D3D11_TEXTURE2D_DESC {
                Usage: D3D11_USAGE_STAGING,
                BindFlags: 0,
                MiscFlags: 0,
                CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                ..description
            };
            let mut copy = None;
            gpu.device.CreateTexture2D(&staging, None, Some(&mut copy)).unwrap();
            let copy = copy.unwrap();
            gpu.context.CopyResource(&copy, texture);
            let mut map = D3D11_MAPPED_SUBRESOURCE::default();
            gpu.context.Map(&copy, 0, D3D11_MAP_READ, 0, Some(&mut map)).unwrap();
            let rows = (0..description.Height as usize).flat_map(|y| {
                let row = map.pData.cast::<u8>().add(y * map.RowPitch as usize).cast::<u32>();
                std::slice::from_raw_parts(row, description.Width as usize).to_vec()
            });
            let out = rows.collect();
            gpu.context.Unmap(&copy, 0);
            out
        }
    }

    #[test]
    fn picture_keeps_its_shape() {
        let rect = |content, frame| {
            let r = fit(content, frame);
            (r.left, r.top, r.right - r.left, r.bottom - r.top)
        };
        assert_eq!(rect((2560, 1440), (1920, 1080)), (0, 0, 1920, 1080));
        assert_eq!(rect((1000, 1000), (1920, 1080)), (420, 0, 1080, 1080));
        assert_eq!(rect((3440, 1440), (1920, 1080)), (0, 138, 1920, 804));
        assert_eq!(rect((1, 4000), (1920, 1080)), (959, 0, 1, 1080));
    }
}
