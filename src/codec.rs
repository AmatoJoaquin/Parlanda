//! H.264 por hardware con Media Foundation: el mismo camino sirve para NVIDIA, AMD e Intel.

use std::{
    sync::{OnceLock, mpsc::Sender},
    thread,
};

use anyhow::{Context, Result, anyhow};
use windows::{
    Win32::{
        Graphics::Direct3D11::ID3D11Texture2D,
        Media::MediaFoundation::*,
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree},
            Variant::VARIANT,
        },
    },
    core::{GUID, Interface},
};

use crate::gpu::{Gpu, Size};

pub const FPS: u32 = 60;
/// Unidades de 100 ns, las de Media Foundation.
const FRAME_TIME: i64 = 10_000_000 / FPS as i64;

/// Lo que avisa el codificador: puede recibir otro cuadro, o tiene uno listo.
pub enum Signal {
    NeedInput,
    HaveOutput,
}

pub struct Packet {
    pub key: bool,
    pub time: i64,
    pub data: Vec<u8>,
}

pub struct Encoder {
    transform: IMFTransform,
    options: ICodecAPI,
    header: Vec<u8>,
    _manager: IMFDXGIDeviceManager,
}

struct Events(IMFMediaEventGenerator);
// Los objetos de Media Foundation se pueden usar desde cualquier hilo.
unsafe impl Send for Events {}

impl Encoder {
    /// `id` acompaña a sus avisos: dos codificadores pueden avisar por el mismo canal.
    pub fn new(gpu: &Gpu, size: Size, bitrate: u32, id: u32, signals: Sender<(u32, Signal)>) -> Result<Self> {
        unsafe {
            start_media_foundation()?;
            let transform = hardware_encoder(gpu)?;
            let attributes = transform.GetAttributes()?;
            attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)?;
            let manager = share_device(gpu, &transform)?;

            let options: ICodecAPI = transform.cast()?;
            let set = |name: &str, option: &GUID, value: VARIANT| {
                // Cada fabricante admite un subconjunto; lo que falte queda en su valor normal.
                if let Err(e) = options.SetValue(option, &value) {
                    eprintln!("[video] el codificador no acepta {name}: {e}");
                }
            };
            set("baja latencia", &CODECAPI_AVLowLatencyMode, true.into());
            set(
                "bitrate constante",
                &CODECAPI_AVEncCommonRateControlMode,
                (eAVEncCommonRateControlMode_CBR.0 as u32).into(),
            );
            set("bitrate", &CODECAPI_AVEncCommonMeanBitRate, bitrate.into());
            // Un décimo de segundo: los cuadros completos no llegan como una ráfaga enorme.
            set("búfer", &CODECAPI_AVEncCommonBufferSize, (bitrate / 10).into());
            // Los cuadros completos se piden cuando hacen falta, no por reloj.
            set("intervalo de cuadros completos", &CODECAPI_AVEncMPVGOPSize, u32::MAX.into());
            set("cuadros B", &CODECAPI_AVEncMPVDefaultBPictureCount, 0u32.into());

            let output = video_type(&MFVideoFormat_H264, size)?;
            output.SetUINT32(&MF_MT_AVG_BITRATE, bitrate)?;
            output.SetUINT32(&MF_MT_MPEG2_PROFILE, eAVEncH264VProfile_High.0 as u32)?;
            transform.SetOutputType(0, &output, 0).context("resolución no admitida por la GPU")?;
            transform.SetInputType(0, &video_type(&MFVideoFormat_NV12, size)?, 0)?;

            let events = Events(transform.cast()?);
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            thread::Builder::new().name("codificador".into()).spawn(move || {
                let events = events;
                // Termina solo cuando `Drop` apaga el codificador.
                while let Ok(event) = events.0.GetEvent(MEDIA_EVENT_GENERATOR_GET_EVENT_FLAGS(0)) {
                    let signal = match event.GetType().map(|kind| MF_EVENT_TYPE(kind as i32)) {
                        Ok(kind) if kind == METransformNeedInput => Signal::NeedInput,
                        Ok(kind) if kind == METransformHaveOutput => Signal::HaveOutput,
                        _ => continue,
                    };
                    if signals.send((id, signal)).is_err() {
                        break;
                    }
                }
            })?;
            Ok(Self { transform, options, header: Vec::new(), _manager: manager })
        }
    }

    pub fn set_bitrate(&self, bitrate: u32) {
        for (option, value) in
            [(&CODECAPI_AVEncCommonMeanBitRate, bitrate), (&CODECAPI_AVEncCommonBufferSize, bitrate / 10)]
        {
            if let Err(e) = unsafe { self.options.SetValue(option, &value.into()) } {
                eprintln!("[video] no se pudo cambiar el bitrate: {e}");
            }
        }
    }

    /// Solo después de un `Signal::NeedInput`.
    pub fn feed(&self, picture: &ID3D11Texture2D, time: i64, key: bool) -> Result<()> {
        unsafe {
            if key {
                self.options.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &1u32.into())?;
            }
            let buffer = MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, picture, 0, false)?;
            let length = buffer.cast::<IMF2DBuffer>()?.GetContiguousLength()?;
            buffer.SetCurrentLength(length)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            sample.SetSampleDuration(FRAME_TIME)?;
            self.transform.ProcessInput(0, &sample, 0)?;
        }
        Ok(())
    }

    /// Solo después de un `Signal::HaveOutput`.
    pub fn take(&mut self) -> Result<Option<Packet>> {
        unsafe {
            let sample = match output(&self.transform) {
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                    let kind = self.transform.GetOutputAvailableType(0, 0)?;
                    self.transform.SetOutputType(0, &kind, 0)?;
                    return Ok(None);
                }
                other => other?,
            };
            let Some(sample) = sample else { return Ok(None) };
            let key = sample.GetUINT32(&MFSampleExtension_CleanPoint).unwrap_or(0) != 0;
            let mut data = bytes(&sample)?;
            if key && !has_parameters(&data) {
                // Quien empieza a mirar necesita los parámetros junto al cuadro completo.
                if self.header.is_empty() {
                    let kind = self.transform.GetOutputCurrentType(0)?;
                    let mut header = vec![0; kind.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER)? as usize];
                    kind.GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)?;
                    self.header = header;
                }
                data.splice(0..0, self.header.iter().copied());
            }
            Ok(Some(Packet { key, time: sample.GetSampleTime()?, data }))
        }
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0);
            if let Ok(shutdown) = self.transform.cast::<IMFShutdown>() {
                let _ = shutdown.Shutdown();
            }
        }
    }
}

/// Una vez por proceso y sin apagarlo nunca: hay hilos y objetos del códec que terminan después
/// de soltarlo, y sin la plataforma debajo la app se cae.
pub fn start_media_foundation() -> Result<()> {
    static STARTED: OnceLock<windows::core::Result<()>> = OnceLock::new();
    let started = STARTED.get_or_init(|| unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) });
    started.clone().context("falta Media Foundation en este Windows")
}

fn hardware_encoder(gpu: &Gpu) -> Result<IMFTransform> {
    let kind = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Video, guidSubtype: MFVideoFormat_H264 };
    unsafe {
        // En equipos con dos GPU, el codificador tiene que ser el de la que captura.
        let mut filter = None;
        MFCreateAttributes(&mut filter, 1)?;
        let filter = filter.context("sin atributos")?;
        let luid = gpu.luid()?;
        let luid = (luid.LowPart as u64 | (luid.HighPart as u64) << 32).to_le_bytes();
        filter.SetBlob(&MFT_ENUM_ADAPTER_LUID, &luid)?;
        let (mut list, mut count) = (std::ptr::null_mut(), 0);
        MFTEnum2(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&kind),
            &filter,
            &mut list,
            &mut count,
        )?;
        let found: Vec<IMFActivate> = (0..count as usize).filter_map(|i| (*list.add(i)).take()).collect();
        CoTaskMemFree(Some(list.cast()));
        found
            .iter()
            .find_map(|activate| activate.ActivateObject().ok())
            .ok_or_else(|| anyhow!("esta GPU no tiene codificador H.264, o falta actualizar su driver"))
    }
}

fn share_device(gpu: &Gpu, transform: &IMFTransform) -> Result<IMFDXGIDeviceManager> {
    unsafe {
        let (mut token, mut manager) = (0, None);
        MFCreateDXGIDeviceManager(&mut token, &mut manager)?;
        let manager = manager.context("sin administrador de dispositivo")?;
        manager.ResetDevice(&gpu.device, token)?;
        transform.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize)?;
        Ok(manager)
    }
}

fn video_type(format: &GUID, size: Size) -> Result<IMFMediaType> {
    let pair = |a: u32, b: u32| (a as u64) << 32 | b as u64;
    unsafe {
        let kind = MFCreateMediaType()?;
        kind.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
        kind.SetGUID(&MF_MT_SUBTYPE, format)?;
        kind.SetUINT64(&MF_MT_FRAME_SIZE, pair(size.0, size.1))?;
        kind.SetUINT64(&MF_MT_FRAME_RATE, pair(FPS, 1))?;
        kind.SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, pair(1, 1))?;
        kind.SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_PRIMARIES, MFVideoPrimaries_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)?;
        kind.SetUINT32(&MF_MT_YUV_MATRIX, MFVideoTransferMatrix_BT709.0 as u32)?;
        kind.SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, MFNominalRange_16_235.0 as u32)?;
        Ok(kind)
    }
}

/// Pide un cuadro terminado; el códec pone la memoria.
unsafe fn output(transform: &IMFTransform) -> windows::core::Result<Option<IMFSample>> {
    let mut buffer = [MFT_OUTPUT_DATA_BUFFER::default()];
    let mut status = 0;
    unsafe {
        let result = transform.ProcessOutput(0, &mut buffer, &mut status);
        let sample = std::mem::ManuallyDrop::take(&mut buffer[0].pSample);
        std::mem::ManuallyDrop::drop(&mut buffer[0].pEvents);
        result.map(|()| sample)
    }
}

fn bytes(sample: &IMFSample) -> Result<Vec<u8>> {
    unsafe {
        let buffer = sample.ConvertToContiguousBuffer()?;
        let (mut data, mut length) = (std::ptr::null_mut(), 0);
        buffer.Lock(&mut data, None, Some(&mut length))?;
        let copy = std::slice::from_raw_parts(data, length as usize).to_vec();
        buffer.Unlock()?;
        Ok(copy)
    }
}

/// Si entre las primeras unidades del cuadro viene la de parámetros (SPS, tipo 7).
fn has_parameters(data: &[u8]) -> bool {
    data.windows(4).take(64).any(|w| w[..3] == [0, 0, 1] && w[3] & 0x1F == 7)
}

/// El decodificador de Windows, que usa el de la GPU.
pub struct Decoder {
    transform: IMFTransform,
    _manager: IMFDXGIDeviceManager,
}

impl Decoder {
    pub fn new(gpu: &Gpu, size: Size) -> Result<Self> {
        unsafe {
            start_media_foundation()?;
            let transform: IMFTransform = CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)?;
            transform.GetAttributes()?.SetUINT32(&MF_LOW_LATENCY, 1)?;
            let manager = share_device(gpu, &transform)?;
            transform.SetInputType(0, &video_type(&MFVideoFormat_H264, size)?, 0)?;
            let decoder = Self { transform, _manager: manager };
            decoder.choose_output()?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            decoder.transform.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(decoder)
        }
    }

    fn choose_output(&self) -> Result<()> {
        unsafe {
            for i in 0.. {
                let kind = self.transform.GetOutputAvailableType(0, i)?;
                if kind.GetGUID(&MF_MT_SUBTYPE)? == MFVideoFormat_NV12 {
                    self.transform.SetOutputType(0, &kind, 0)?;
                    break;
                }
            }
        }
        Ok(())
    }

    /// Decodifica un cuadro y entrega los que queden listos: textura, índice y hora.
    pub fn decode(
        &self,
        packet: &[u8],
        time: i64,
        mut ready: impl FnMut(&ID3D11Texture2D, u32, i64) -> Result<()>,
    ) -> Result<()> {
        unsafe {
            let buffer = MFCreateMemoryBuffer(packet.len() as u32)?;
            let mut memory = std::ptr::null_mut();
            buffer.Lock(&mut memory, None, None)?;
            memory.copy_from_nonoverlapping(packet.as_ptr(), packet.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(packet.len() as u32)?;
            let sample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(time)?;
            self.transform.ProcessInput(0, &sample, 0)?;
            loop {
                match output(&self.transform) {
                    Ok(Some(sample)) => {
                        let buffer: IMFDXGIBuffer = sample.GetBufferByIndex(0)?.cast()?;
                        let mut texture: Option<ID3D11Texture2D> = None;
                        buffer.GetResource(&ID3D11Texture2D::IID, (&raw mut texture).cast())?;
                        let texture = texture.context("cuadro sin textura")?;
                        ready(&texture, buffer.GetSubresourceIndex()?, sample.GetSampleTime()?)?;
                    }
                    Ok(None) => return Ok(()),
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(()),
                    Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.choose_output()?,
                    Err(e) => return Err(e.into()),
                }
            }
        }
    }
}


#[cfg(test)]
mod tests {
    use super::*;
    use crate::gpu::{Converter, tests::pixels};
    use std::{
        sync::mpsc,
        time::{Duration, Instant},
    };
    use windows::Win32::Graphics::{Direct3D11::*, Dxgi::Common::*};

    /// Cuatro franjas de color y una barra blanca que avanza.
    fn picture(size: Size, n: u32) -> Vec<u32> {
        let bar = (n * 8) % size.0;
        (0..size.0 * size.1)
            .map(|i| match (i % size.0, i / size.0) {
                (x, _) if x >= bar && x < bar + 40 => 0xFFFFFFFF,
                (_, y) => [0xFFE02020, 0xFF20C040, 0xFF2040E0, 0xFF202020][(y * 4 / size.1) as usize],
            })
            .collect()
    }

    fn close(a: u32, b: u32) -> bool {
        (0..3).all(|c| ((a >> (8 * c)) as u8).abs_diff((b >> (8 * c)) as u8) < 14)
    }

    fn round_trip(source: Size, size: Size, bitrate: u32, count: u32) {
        let (gpu, viewer) = (Gpu::for_video().unwrap(), Gpu::for_video().unwrap());
        let (tx, signals) = mpsc::channel();
        let started = Instant::now();
        let mut encoder = Encoder::new(&gpu, size, bitrate, 0, tx).unwrap();
        let decoder = Decoder::new(&viewer, size).unwrap();
        eprintln!("{size:?}: arranque {:?}", started.elapsed());
        let to_yuv = Converter::to_yuv(&gpu, source, size).unwrap();
        let both = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
        let plain = D3D11_RESOURCE_MISC_FLAG(0);
        let input = gpu.texture(source, DXGI_FORMAT_B8G8R8A8_UNORM, both, plain).unwrap();
        let yuv: Vec<_> = (0..4)
            .map(|_| gpu.texture(size, DXGI_FORMAT_NV12, D3D11_BIND_RENDER_TARGET, plain).unwrap())
            .collect();
        let shown = viewer.texture(source, DXGI_FORMAT_B8G8R8A8_UNORM, both, plain).unwrap();
        let mut to_rgb = None;

        let (mut encode, mut decode, mut keys, mut total) = (Duration::ZERO, Duration::ZERO, vec![], 0);
        for n in 0..count {
            let expected = picture(source, n);
            unsafe {
                gpu.context.UpdateSubresource(&input, 0, None, expected.as_ptr().cast(), source.0 * 4, 0);
            }
            let surface = &yuv[n as usize % 4];
            to_yuv.run(&input, 0, source, surface).unwrap();
            let t = Instant::now();
            loop {
                match signals.recv_timeout(Duration::from_secs(2)).expect("el codificador no pide cuadros") {
                    (_, Signal::NeedInput) => break,
                    (_, Signal::HaveOutput) => panic!("salida que nadie pidió"),
                }
            }
            encoder.feed(surface, n as i64 * FRAME_TIME, n == 0 || n == 40).unwrap();
            // Un cuadro entra, ese mismo cuadro sale: el codificador no acumula retraso.
            let packet = loop {
                let signal = signals.recv_timeout(Duration::from_secs(2)).expect("retiene cuadros");
                if matches!(signal, (_, Signal::HaveOutput))
                    && let Some(packet) = encoder.take().unwrap()
                {
                    break packet;
                }
                assert!(matches!(signal, (_, Signal::HaveOutput)), "pide otro cuadro antes de entregar este");
            };
            encode += t.elapsed();
            assert_eq!(packet.time, n as i64 * FRAME_TIME);
            total += packet.data.len();
            if packet.key {
                keys.push(n);
                assert!(has_parameters(&packet.data));
            }
            let t = Instant::now();
            let mut frames = 0;
            decoder
                .decode(&packet.data, packet.time, |texture, slice, time| {
                    frames += 1;
                    assert_eq!(time, packet.time);
                    let converter = to_rgb.get_or_insert_with(|| {
                        Converter::to_rgb(&viewer, crate::gpu::texture_size(texture), source).unwrap()
                    });
                    converter.run(texture, slice, size, &shown)
                })
                .unwrap();
            decode += t.elapsed();
            assert_eq!(frames, 1, "el decodificador retiene cuadros en {n}");
            if n % 30 == 29 {
                let got = pixels(&viewer, &shown);
                let bad = got.iter().zip(&expected).filter(|(a, b)| !close(**a, **b)).count();
                let share = bad as f32 / got.len() as f32;
                assert!(share < 0.03, "cuadro {n}: {:.1}% de píxeles con otro color", share * 100.0);
            }
        }
        assert_eq!(keys, [0, 40], "cuadros completos fuera de lugar");
        eprintln!(
            "{size:?}: codificar {:?}, decodificar {:?} por cuadro, {:.1} Mbps",
            encode / count,
            decode / count,
            total as f64 * 8.0 * 60.0 / count as f64 / 1e6
        );
    }

    /// Necesita una GPU con H.264: `cargo test --release gpu_ -- --ignored --nocapture --test-threads 1`.
    #[test]
    #[ignore]
    fn gpu_video_round_trip() {
        round_trip((1280, 720), (1280, 720), 5_000_000, 120);
        round_trip((2560, 1440), (1920, 1080), 8_000_000, 60);
        round_trip((3840, 2160), (3840, 2160), 30_000_000, 60);
    }
}
