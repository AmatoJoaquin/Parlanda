//! La webcam, con Media Foundation. Un hilo espera cada imagen y se queda con la última, que se sube
//! a la GPU recién cuando se la necesita.

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering::Relaxed},
    },
    thread::{self, JoinHandle},
};

use anyhow::{Context, Result, anyhow, bail, ensure};
use windows::{
    Win32::{
        Foundation::E_ACCESSDENIED,
        Graphics::{
            Direct3D11::{D3D11_BIND_RENDER_TARGET, D3D11_RESOURCE_MISC_FLAG, ID3D11Texture2D},
            Dxgi::Common::DXGI_FORMAT_B8G8R8A8_UNORM,
        },
        Media::MediaFoundation::*,
        System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoTaskMemFree},
    },
    core::{GUID, PWSTR},
};

use crate::{
    capture::{Source, Target},
    codec::start_media_foundation,
    gpu::{Gpu, Size},
};

/// Alcanza para una cara, y casi todas llegan a 30 imágenes por segundo sin comprimir de más.
const TALLEST: u32 = 720;

/// Las cámaras conectadas.
pub fn cameras() -> Vec<Target> {
    let found = devices().unwrap_or_else(|e| {
        eprintln!("[cámara] no se pudieron listar: {e:#}");
        Vec::new()
    });
    found.into_iter().map(|(id, name, _)| Target { source: Source::Camera(id), name }).collect()
}

/// El identificador sale de la dirección del dispositivo: no cambia al enchufar otra.
fn devices() -> Result<Vec<(u64, String, IMFActivate)>> {
    start_media_foundation()?;
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("sin atributos")?;
        attributes.SetGUID(&MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_GUID)?;
        let (mut list, mut count) = (std::ptr::null_mut::<Option<IMFActivate>>(), 0);
        MFEnumDeviceSources(&attributes, &mut list, &mut count)?;
        let found = (0..count as usize).filter_map(|i| {
            let device = list.add(i).read()?;
            let link = text(&device, &MF_DEVSOURCE_ATTRIBUTE_SOURCE_TYPE_VIDCAP_SYMBOLIC_LINK)?;
            let id = u64::from_le_bytes(*blake3::hash(link.as_bytes()).as_bytes().first_chunk()?);
            let name = text(&device, &MF_DEVSOURCE_ATTRIBUTE_FRIENDLY_NAME).unwrap_or("Cámara".into());
            Some((id, name, device))
        });
        let found = found.collect();
        CoTaskMemFree(Some(list.cast()));
        Ok(found)
    }
}

fn text(device: &IMFActivate, key: &GUID) -> Option<String> {
    unsafe {
        let (mut value, mut length) = (PWSTR::null(), 0);
        device.GetAllocatedString(key, &mut value, &mut length).ok()?;
        let text = value.to_string().ok();
        CoTaskMemFree(Some(value.0.cast()));
        text
    }
}

#[derive(Default)]
struct Shared {
    /// La última imagen sin usar, en BGRA y de arriba hacia abajo.
    latest: Mutex<Option<(Vec<u8>, Size)>>,
    failure: Mutex<Option<anyhow::Error>>,
    stop: AtomicBool,
}

pub struct Camera {
    gpu: Gpu,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    texture: Option<(ID3D11Texture2D, Size)>,
}

impl Camera {
    pub fn start(gpu: Gpu, id: u64) -> Self {
        let shared = Arc::new(Shared::default());
        let thread = {
            let shared = shared.clone();
            thread::Builder::new().name("cámara".into()).spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                if let Err(e) = read(id, &shared) {
                    *shared.failure.lock().unwrap() = Some(explain(e));
                }
            })
        };
        Self { gpu, shared, thread: Some(thread.expect("crear hilo de la cámara")), texture: None }
    }

    /// La imagen más nueva, o `None` si todavía no llegó otra.
    pub fn latest(&mut self) -> Result<Option<(ID3D11Texture2D, Size)>> {
        if let Some(e) = self.shared.failure.lock().unwrap().take() {
            return Err(e);
        }
        let Some((pixels, size)) = self.shared.latest.lock().unwrap().take() else { return Ok(None) };
        if self.texture.as_ref().is_none_or(|(_, old)| *old != size) {
            let misc = D3D11_RESOURCE_MISC_FLAG(0);
            let texture = self.gpu.texture(size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET, misc)?;
            self.texture = Some((texture, size));
        }
        let (texture, _) = self.texture.as_ref().context("sin textura")?;
        unsafe { self.gpu.context.UpdateSubresource(texture, 0, None, pixels.as_ptr().cast(), size.0 * 4, 0) };
        Ok(Some((texture.clone(), size)))
    }
}

impl Drop for Camera {
    fn drop(&mut self) {
        self.shared.stop.store(true, Relaxed);
        // Se espera a que la suelte, para que la luz se apague y se pueda volver a abrir.
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Lo que se puede resolver, dicho de modo que se pueda resolver.
fn explain(e: anyhow::Error) -> anyhow::Error {
    let code = e.chain().find_map(|e| e.downcast_ref::<windows::core::Error>()).map(|e| e.code());
    match code {
        Some(E_ACCESSDENIED) => {
            anyhow!("Windows no deja usar la cámara; revisa Configuración > Privacidad > Cámara")
        }
        Some(MF_E_HW_MFT_FAILED_START_STREAMING | MF_E_VIDEO_RECORDING_DEVICE_PREEMPTED) => {
            anyhow!("la cámara la está usando otro programa")
        }
        Some(MF_E_VIDEO_RECORDING_DEVICE_INVALIDATED) => anyhow!("se desconectó la cámara"),
        _ => e,
    }
}

fn open(id: u64, attributes: &IMFAttributes) -> Result<IMFSourceReader> {
    #[cfg(test)]
    if let Some(file) = tests::FILES.lock().unwrap().get(&id) {
        return Ok(unsafe { MFCreateSourceReaderFromURL(&windows::core::HSTRING::from(file.as_path()), attributes)? });
    }
    let (.., device) = devices()?.into_iter().find(|(other, ..)| *other == id).context("esa cámara ya no está")?;
    unsafe {
        let source: IMFMediaSource = device.ActivateObject().context("abrir la cámara")?;
        Ok(MFCreateSourceReaderFromMediaSource(&source, attributes)?)
    }
}

const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;

fn read(id: u64, shared: &Shared) -> Result<()> {
    start_media_foundation()?;
    unsafe {
        let mut attributes = None;
        MFCreateAttributes(&mut attributes, 1)?;
        let attributes = attributes.context("sin atributos")?;
        // Para que entregue siempre el mismo formato, venga como venga de la cámara.
        attributes.SetUINT32(&MF_SOURCE_READER_ENABLE_VIDEO_PROCESSING, 1)?;
        let reader = open(id, &attributes)?;
        if let Some(best) = best_type(&reader) {
            reader.SetCurrentMediaType(VIDEO, None, &best)?;
        }
        let wanted = MFCreateMediaType()?;
        wanted.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        wanted.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_RGB32)?;
        reader.SetCurrentMediaType(VIDEO, None, &wanted).context("formato de la cámara")?;
        let mut format = layout(&reader)?;

        while !shared.stop.load(Relaxed) {
            let (mut flags, mut sample) = (0, None);
            reader.ReadSample(VIDEO, 0, None, Some(&mut flags), None, Some(&mut sample))?;
            if flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                format = layout(&reader)?;
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                bail!("la cámara dejó de enviar imagen");
            }
            if let Some(sample) = sample {
                let pixels = copy(&sample.ConvertToContiguousBuffer()?, format)?;
                *shared.latest.lock().unwrap() = Some((pixels, format.size));
                #[cfg(test)]
                thread::sleep(std::time::Duration::from_millis(33)); // Un archivo se lee de corrido.
            }
        }
    }
    Ok(())
}

/// El tamaño más grande que no pase de 720 líneas y, entre iguales, el más fluido.
fn best_type(reader: &IMFSourceReader) -> Option<IMFMediaType> {
    let types = (0..).map_while(|i| unsafe { reader.GetNativeMediaType(VIDEO, i) }.ok());
    types
        .filter_map(|kind| {
            let (width, height) = pair(&kind, &MF_MT_FRAME_SIZE)?;
            let (frames, seconds) = pair(&kind, &MF_MT_FRAME_RATE).unwrap_or((30, 1));
            let rate = (frames / seconds.max(1)).min(60);
            // A menos de 24 se ve a saltos: es preferible una más chica.
            let order = (height <= TALLEST, rate >= 24, if height <= TALLEST { width * height } else { u32::MAX - width * height }, rate);
            Some((order, kind))
        })
        .max_by_key(|(order, _)| *order)
        .map(|(_, kind)| kind)
}

/// Dos números de 32 bits que viajan juntos: un tamaño o una fracción.
fn pair(kind: &IMFMediaType, key: &GUID) -> Option<Size> {
    let both = unsafe { kind.GetUINT64(key) }.ok()?;
    Some(((both >> 32) as u32, both as u32))
}

/// Cómo vienen las imágenes.
#[derive(Clone, Copy)]
struct Layout {
    /// Lo que se ve.
    size: Size,
    /// Renglones que trae: algunas rellenan hasta un múltiplo de 16.
    rows: u32,
    /// Bytes de un renglón al siguiente: negativo si viene de abajo hacia arriba.
    stride: i32,
}

fn layout(reader: &IMFSourceReader) -> Result<Layout> {
    let kind = unsafe { reader.GetCurrentMediaType(VIDEO)? };
    let mut size = pair(&kind, &MF_MT_FRAME_SIZE).context("la cámara no dice su tamaño")?;
    ensure!((16..=4096).contains(&size.0) && (16..=4096).contains(&size.1), "tamaño inválido");
    let stride = unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.map_or(size.0 as i32 * 4, |stride| stride as i32);
    let rows = size.1;
    // Desde dónde y cuánto se ve, en un `MFVideoArea`: el tamaño son los últimos dos números.
    let mut area = [0; 16];
    if unsafe { kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None) }.is_ok() {
        let side = |at: usize| u32::from_le_bytes([area[at], area[at + 1], area[at + 2], area[at + 3]]);
        size = (side(8).clamp(16, size.0), side(12).clamp(16, size.1));
    }
    Ok(Layout { size, rows, stride })
}

fn copy(buffer: &IMFMediaBuffer, Layout { size: (width, height), rows, stride }: Layout) -> Result<Vec<u8>> {
    let (row, step, rows) = (width as usize * 4, stride.unsigned_abs() as usize, rows as usize);
    let mut pixels = vec![0; row * height as usize];
    unsafe {
        let (mut start, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut start, None, Some(&mut length))?;
        let whole = step >= row && length as usize >= step * (rows - 1) + row;
        if whole {
            let from = std::slice::from_raw_parts(start, length as usize);
            for (i, line) in pixels.chunks_exact_mut(row).enumerate() {
                let i = if stride < 0 { rows - 1 - i } else { i };
                line.copy_from_slice(&from[i * step..][..row]);
            }
        }
        buffer.Unlock()?;
        ensure!(whole, "imagen incompleta");
    }
    Ok(pixels)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use std::{collections::BTreeMap, path::PathBuf, time::Duration};
    use windows::core::HSTRING;

    /// Archivos que se hacen pasar por una cámara: este equipo puede no tener ninguna.
    pub static FILES: Mutex<BTreeMap<u64, PathBuf>> = Mutex::new(BTreeMap::new());

    /// Un video de `size` con la mitad de arriba roja, la de abajo a la izquierda verde y el resto azul.
    pub fn fake(id: u64, size: Size, frames: i64) {
        start_media_foundation().unwrap();
        let path = std::env::temp_dir().join(format!("parlanda camara {} {id}.mp4", std::process::id()));
        let kind = |subtype: &GUID| unsafe {
            let kind = MFCreateMediaType().unwrap();
            kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video).unwrap();
            kind.SetGUID(&MF_MT_SUBTYPE, subtype).unwrap();
            kind.SetUINT64(&MF_MT_FRAME_SIZE, (size.0 as u64) << 32 | size.1 as u64).unwrap();
            kind.SetUINT64(&MF_MT_FRAME_RATE, 30 << 32 | 1).unwrap();
            kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, 1 << 32 | 1).unwrap();
            kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32).unwrap();
            kind
        };
        unsafe {
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path.as_path()), None, None).unwrap();
            let out = kind(&MFVideoFormat_H264);
            out.SetUINT32(&MF_MT_AVG_BITRATE, 4_000_000).unwrap();
            let stream = writer.AddStream(&out).unwrap();
            let input = kind(&MFVideoFormat_RGB32);
            input.SetUINT32(&MF_MT_DEFAULT_STRIDE, size.0 * 4).unwrap();
            writer.SetInputMediaType(stream, &input, None).unwrap();
            writer.BeginWriting().unwrap();
            let pixels: Vec<u32> = (0..size.0 * size.1)
                .map(|i| match (i % size.0 < size.0 / 2, i / size.0 < size.1 / 2) {
                    (_, true) => 0xFFFF0000,
                    (true, false) => 0xFF00FF00,
                    (false, false) => 0xFF0000FF,
                })
                .collect();
            for i in 0..frames {
                let buffer = MFCreateMemoryBuffer(size.0 * size.1 * 4).unwrap();
                let mut start = std::ptr::null_mut();
                buffer.Lock(&mut start, None, None).unwrap();
                start.copy_from_nonoverlapping(pixels.as_ptr().cast(), pixels.len() * 4);
                buffer.Unlock().unwrap();
                buffer.SetCurrentLength(size.0 * size.1 * 4).unwrap();
                let sample = MFCreateSample().unwrap();
                sample.AddBuffer(&buffer).unwrap();
                sample.SetSampleTime(i * 333_333).unwrap();
                sample.SetSampleDuration(333_333).unwrap();
                writer.WriteSample(stream, &sample).unwrap();
            }
            writer.Finalize().unwrap();
        }
        FILES.lock().unwrap().insert(id, path);
    }

    #[test]
    fn the_picture_comes_upright_and_with_its_colors() {
        const SIZE: Size = (640, 360);
        fake(1, SIZE, 30);
        let shared = Arc::new(Shared::default());
        let reader = {
            let shared = shared.clone();
            thread::spawn(move || {
                let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
                read(1, &shared)
            })
        };
        let picture = (0..200).find_map(|_| {
            thread::sleep(Duration::from_millis(20));
            shared.latest.lock().unwrap().take()
        });
        shared.stop.store(true, Relaxed);
        reader.join().unwrap().unwrap();
        let (pixels, size) = picture.expect("no llegó ninguna imagen");
        assert_eq!(size, SIZE);
        // Azul, verde y rojo del píxel en esa parte de la imagen.
        let at = |x: u32, y: u32| {
            let i = ((y * size.1 / 4) * size.0 + x * size.0 / 4) as usize * 4;
            [pixels[i], pixels[i + 1], pixels[i + 2]].map(|c| c > 128)
        };
        assert_eq!((at(1, 1), at(3, 1)), ([false, false, true], [false, false, true]), "arriba, rojo");
        assert_eq!((at(1, 3), at(3, 3)), ([false, true, false], [true, false, false]), "abajo, verde y azul");
        let _ = std::fs::remove_file(FILES.lock().unwrap().remove(&1).unwrap());
    }

    #[test]
    fn a_camera_that_is_gone_says_so() {
        let shared = Shared::default();
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        assert!(read(u64::MAX, &shared).unwrap_err().to_string().contains("ya no está"));
        cameras(); // Con o sin cámaras, no falla.
    }
}
