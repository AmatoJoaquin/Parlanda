//! La foto de perfil. Se guarda y se manda un solo JPEG cuadrado, y cada quien lo reduce al tamaño
//! exacto en que lo dibuja: achicarlo de más en el camino, o dejar que lo haga la GPU, la ve borrosa.

use std::{
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use anyhow::{Context, Result, ensure};
use egui::{Color32, ColorImage};
use windows::{
    Win32::{
        Foundation::{ERROR_CANCELLED, HWND},
        Graphics::Imaging::*,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, IStream,
                STATFLAG_NONAME, STREAM_SEEK_SET, StructuredStorage::PROPBAG2,
            },
            Variant::VARIANT,
        },
        UI::Shell::{
            Common::COMDLG_FILTERSPEC, FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FileOpenDialog, IFileOpenDialog,
            SHCreateMemStream, SIGDN_FILESYSPATH,
        },
    },
    core::{HRESULT, HSTRING, Interface, PWSTR, w},
};

use crate::config::folder;

/// El JPEG tal como viaja, o nada si no hay foto.
pub type Photo = Arc<[u8]>;

/// Lado de la foto guardada. En las tarjetas ocupa como mucho 120 píxeles, con la pantalla al 300 %.
const SIDE: u32 = 512;
const QUALITY: f32 = 0.92;
/// Lo más que se acepta de otro: lo que pesaría sin comprimir. Una foto normal ronda los 100 KB.
pub const MAX_BYTES: usize = (SIDE * SIDE * 3) as usize;

fn path() -> Option<PathBuf> {
    Some(folder()?.join("foto.jpg"))
}

/// La foto que se eligió alguna vez.
pub fn load() -> Photo {
    path().and_then(|path| fs::read(path).ok()).unwrap_or_default().into()
}

/// Guarda la foto, o la borra si no hay.
pub fn save(photo: &[u8]) -> Result<()> {
    let path = path().context("no hay carpeta de usuario")?;
    if photo.is_empty() {
        return Ok(if path.exists() { fs::remove_file(path)? });
    }
    fs::create_dir_all(path.parent().expect("la ruta tiene carpeta"))?;
    let temp = path.with_extension("tmp");
    fs::write(&temp, photo)?;
    Ok(fs::rename(temp, path)?)
}

/// Pide una imagen con la ventana de Windows y la deja lista. `None` si cancelaron. Tarda lo que
/// tarde la persona: va en un hilo propio.
pub fn choose(owner: isize) -> Result<Option<Vec<u8>>> {
    let path = unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let dialog: IFileOpenDialog = CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        dialog.SetTitle(w!("Elegir foto de perfil"))?;
        dialog.SetFileTypes(&[COMDLG_FILTERSPEC {
            pszName: w!("Imágenes"),
            pszSpec: w!("*.jpg;*.jpeg;*.jfif;*.png;*.webp;*.heic;*.heif;*.avif;*.bmp;*.gif;*.tif;*.tiff"),
        }])?;
        dialog.SetOptions(dialog.GetOptions()? | FOS_FORCEFILESYSTEM | FOS_FILEMUSTEXIST)?;
        match dialog.Show(Some(HWND(owner as _))) {
            Err(e) if e.code() == HRESULT::from_win32(ERROR_CANCELLED.0) => return Ok(None),
            shown => shown?,
        }
        let name = dialog.GetResult()?.GetDisplayName(SIGDN_FILESYSPATH)?;
        let path = name.to_string();
        CoTaskMemFree(Some(name.0.cast()));
        PathBuf::from(path?)
    };
    prepare(&path).map(Some)
}

/// Cualquier imagen que Windows sepa abrir, como un cuadrado con el centro de la original.
fn prepare(path: &Path) -> Result<Vec<u8>> {
    unsafe {
        let wic = factory()?;
        let access = windows::Win32::Foundation::GENERIC_READ;
        let options = WICDecodeMetadataCacheOnDemand;
        let decoder = wic
            .CreateDecoderFromFilename(&HSTRING::from(path), None, access, options)
            .context("Windows no puede abrir ese archivo como imagen")?;
        let frame = decoder.GetFrame(0)?;
        let turned = wic.CreateBitmapFlipRotator()?;
        turned.Initialize(&frame, upright(&frame))?;
        // Girar por filas relee la imagen entera cada vez, salvo que ya esté en memoria.
        let whole = wic.CreateBitmapFromSource(&turned, WICBitmapCacheOnLoad)?;
        let mut pixels = square(&wic, &whole.cast()?, SIDE)?;
        // Un JPEG no guarda transparencia: lo transparente toma el gris de los paneles.
        for pixel in pixels.chunks_exact_mut(4) {
            let clear = 255 - pixel[3] as u32;
            for (channel, back) in pixel.iter_mut().zip([0x35, 0x2F, 0x2C]) {
                *channel = (*channel as u32 + (back * clear + 127) / 255).min(255) as u8;
            }
        }
        encode(&wic, &pixels, SIDE)
    }
}

/// Los píxeles para dibujar la foto con `side` de lado. Puede venir de otro equipo: solo se acepta
/// un JPEG del tamaño esperado.
pub fn draw(photo: &[u8], side: u32) -> Result<ColorImage> {
    unsafe {
        let wic = factory()?;
        let decoder: IWICBitmapDecoder = CoCreateInstance(&CLSID_WICJpegDecoder, None, CLSCTX_INPROC_SERVER)?;
        decoder.Initialize(&SHCreateMemStream(Some(photo)).context("sin memoria")?, WICDecodeMetadataCacheOnDemand)?;
        let frame = decoder.GetFrame(0)?;
        let (width, height) = size(&frame)?;
        ensure!(width <= SIDE && height <= SIDE, "foto de {width}×{height}");
        let pixels = square(&wic, &frame.cast()?, side)?;
        let colors = pixels.chunks_exact(4).map(|p| Color32::from_rgb(p[2], p[1], p[0])).collect();
        Ok(ColorImage::new([side as usize; 2], colors))
    }
}

fn factory() -> Result<IWICImagingFactory> {
    Ok(unsafe { CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER)? })
}

fn size(image: &IWICBitmapSource) -> Result<(u32, u32)> {
    let (mut width, mut height) = (0, 0);
    unsafe { image.GetSize(&mut width, &mut height)? };
    ensure!(width > 0 && height > 0, "la imagen está vacía");
    Ok((width, height))
}

/// Cómo hay que girar una foto de celular para verla derecha.
fn upright(frame: &IWICBitmapFrameDecode) -> WICBitmapTransformOptions {
    let orientation = || unsafe {
        let mut value = Default::default();
        frame.GetMetadataQueryReader()?.GetMetadataByName(w!("System.Photo.Orientation"), &mut value)?;
        u16::try_from(&value)
    };
    let (quarter, half, three) =
        (WICBitmapTransformRotate90, WICBitmapTransformRotate180, WICBitmapTransformRotate270);
    let turn = |a: WICBitmapTransformOptions, b: WICBitmapTransformOptions| WICBitmapTransformOptions(a.0 | b.0);
    match orientation().unwrap_or(1) {
        2 => WICBitmapTransformFlipHorizontal,
        3 => half,
        4 => WICBitmapTransformFlipVertical,
        5 => turn(three, WICBitmapTransformFlipHorizontal),
        6 => quarter,
        7 => turn(quarter, WICBitmapTransformFlipHorizontal),
        8 => three,
        _ => WICBitmapTransformRotate0,
    }
}

/// El cuadrado del centro, reducido a `side` de lado, en BGRA con la transparencia ya aplicada.
fn square(wic: &IWICImagingFactory, image: &IWICBitmapSource, side: u32) -> Result<Vec<u8>> {
    let (width, height) = size(image)?;
    let least = width.min(height) as i32;
    let center = WICRect {
        X: (width as i32 - least) / 2,
        Y: (height as i32 - least) / 2,
        Width: least,
        Height: least,
    };
    unsafe {
        // shortcut: no convierte perfiles de color, así que una foto Display P3 se ve algo menos viva.
        let colors = wic.CreateFormatConverter()?;
        let (none, palette) = (WICBitmapDitherTypeNone, WICBitmapPaletteTypeCustom);
        colors.Initialize(image, &GUID_WICPixelFormat32bppPBGRA, none, None, 0.0, palette)?;
        let cut = wic.CreateBitmapClipper()?;
        cut.Initialize(&colors, &center)?;
        let small = wic.CreateBitmapScaler()?;
        small.Initialize(&cut, side, side, WICBitmapInterpolationModeHighQualityCubic)?;
        let mut pixels = vec![0; (side * side * 4) as usize];
        small.CopyPixels(std::ptr::null(), side * 4, &mut pixels)?;
        Ok(pixels)
    }
}

fn encode(wic: &IWICImagingFactory, pixels: &[u8], side: u32) -> Result<Vec<u8>> {
    unsafe {
        let stream = SHCreateMemStream(None).context("sin memoria")?;
        let encoder = wic.CreateEncoder(&GUID_ContainerFormatJpeg, std::ptr::null())?;
        encoder.Initialize(&stream, WICBitmapEncoderNoCache)?;
        let (mut frame, mut options) = (None, None);
        encoder.CreateNewFrame(&mut frame, &mut options)?;
        let (frame, options) = (frame.context("sin cuadro")?, options.context("sin opciones")?);
        // Los colores enteros: por omisión se guardan a la mitad y los bordes rojos se ven sucios.
        for (name, value) in [
            (w!("ImageQuality"), VARIANT::from(QUALITY)),
            (w!("JpegYCrCbSubsampling"), VARIANT::from(WICJpegYCrCbSubsampling444.0 as u8)),
        ] {
            let option = PROPBAG2 { pstrName: PWSTR(name.0 as _), ..Default::default() };
            options.Write(1, &option, &value)?;
        }
        frame.Initialize(&options)?;
        frame.SetSize(side, side)?;
        let mut format = GUID_WICPixelFormat24bppBGR;
        frame.SetPixelFormat(&mut format)?;
        ensure!(format == GUID_WICPixelFormat24bppBGR, "Windows no guarda en ese formato");
        let colors: Vec<u8> = pixels.chunks_exact(4).flat_map(|p| [p[0], p[1], p[2]]).collect();
        frame.WritePixels(side, side * 3, &colors)?;
        frame.Commit()?;
        encoder.Commit()?;
        read_all(&stream)
    }
}

fn read_all(stream: &IStream) -> Result<Vec<u8>> {
    unsafe {
        let mut about = Default::default();
        stream.Stat(&mut about, STATFLAG_NONAME)?;
        stream.Seek(0, STREAM_SEEK_SET, None)?;
        let mut bytes = vec![0; about.cbSize as usize];
        let mut read = 0;
        stream.Read(bytes.as_mut_ptr().cast(), bytes.len() as u32, Some(&mut read)).ok()?;
        ensure!(read as usize == bytes.len(), "la foto quedó incompleta");
        Ok(bytes)
    }
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use windows::Win32::System::Com::COINIT_MULTITHREADED;

    const RED: [u8; 4] = [0, 0, 255, 255];
    const GREEN: [u8; 4] = [0, 200, 0, 255];
    const BLUE: [u8; 4] = [255, 0, 0, 255];
    const GRAY: [u8; 4] = [128, 128, 128, 255];

    fn start() -> IWICImagingFactory {
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        factory().unwrap()
    }

    /// Una foto cualquiera, de un solo color.
    pub fn plain() -> Vec<u8> {
        encode(&start(), &vec![90; 512 * 512 * 4], 512).unwrap()
    }

    /// Un archivo con ese contenido, listo como foto.
    fn prepared(name: &str, bytes: &[u8]) -> Result<Vec<u8>> {
        let path = std::env::temp_dir().join(format!("parlanda foto {} {name}", std::process::id()));
        fs::write(&path, bytes).unwrap();
        let photo = prepare(&path);
        fs::remove_file(path).unwrap();
        photo
    }

    fn near(color: Color32, bgra: [u8; 4]) -> bool {
        [(color.b(), bgra[0]), (color.g(), bgra[1]), (color.r(), bgra[2])].iter().all(|(a, b)| a.abs_diff(*b) < 12)
    }

    /// Un BMP de 32 bits con transparencia, con las filas de arriba abajo.
    fn bmp(width: i32, height: i32, pixel: impl Fn(i32, i32) -> [u8; 4]) -> Vec<u8> {
        let (header, size) = (14 + 108, (width * height * 4) as u32);
        let mut file = b"BM".to_vec();
        for n in [header + size, 0, header, 108, width as u32, -height as u32, 1 | 32 << 16, 3, size, 0, 0, 0, 0] {
            file.extend(n.to_le_bytes());
        }
        for mask in [0x00FF_0000u32, 0xFF00, 0xFF, 0xFF00_0000, 0x7352_4742] {
            file.extend(mask.to_le_bytes());
        }
        file.resize(header as usize, 0);
        file.extend((0..height).flat_map(|y| (0..width).map(move |x| (x, y))).flat_map(|(x, y)| pixel(x, y)));
        file
    }

    #[test]
    fn it_keeps_the_center_of_the_picture() {
        start();
        // 900×300: rojo a los lados, y en el centro verde arriba y azul abajo.
        let wide = bmp(900, 300, |x, y| match (x, y) {
            (300..600, ..150) => GREEN,
            (300..600, _) => BLUE,
            _ => RED,
        });
        let photo = prepared("ancha.bmp", &wide).unwrap();
        for side in [32, 41, 120, 512] {
            let image = draw(&photo, side).unwrap();
            assert_eq!(image.size, [side as usize; 2]);
            let at = |x: f32, y: f32| image[((side as f32 * x) as usize, (side as f32 * y) as usize)];
            for x in [0.1, 0.5, 0.9] {
                assert!(near(at(x, 0.2), GREEN) && near(at(x, 0.8), BLUE), "{side}: {:?} {:?}", at(x, 0.2), at(x, 0.8));
            }
        }
    }

    #[test]
    fn photos_from_a_phone_are_upright() {
        let wic = start();
        // Arriba a la izquierda rojo, a la derecha verde; abajo a la izquierda azul.
        let corner = |x: usize, y: usize| match (x < 256, y < 256) {
            (true, true) => RED,
            (false, true) => GREEN,
            (true, false) => BLUE,
            _ => GRAY,
        };
        // Lo que ve cada esquina de la foto derecha, según el valor que anota el celular.
        let expected = [
            [RED, GREEN, BLUE, GRAY],
            [GREEN, RED, GRAY, BLUE],
            [GRAY, BLUE, GREEN, RED],
            [BLUE, GRAY, RED, GREEN],
            [RED, BLUE, GREEN, GRAY],
            [BLUE, RED, GRAY, GREEN],
            [GRAY, GREEN, BLUE, RED],
            [GREEN, GRAY, RED, BLUE],
        ];
        let pixels: Vec<u8> = (0..512 * 512).flat_map(|i| corner(i % 512, i / 512)).collect();
        let plain = encode(&wic, &pixels, 512).unwrap();
        for (value, corners) in (1u8..).zip(expected) {
            let mut exif = vec![0xFF, 0xE1, 0, 34];
            exif.extend(b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0");
            exif.extend([value, 0, 0, 0, 0, 0, 0]);
            let file = [&plain[..2], &exif, &plain[2..]].concat();
            let image = draw(&prepared(&format!("{value}.jpg"), &file).unwrap(), 64).unwrap();
            let seen = [(16, 16), (48, 16), (16, 48), (48, 48)].map(|at| image[at]);
            assert!(seen.iter().zip(corners).all(|(s, c)| near(*s, c)), "orientación {value}: {seen:?}");
        }
    }

    #[test]
    fn what_is_transparent_takes_the_panel_color() {
        start();
        let half = bmp(200, 200, |x, _| if x < 100 { [0, 0, 0, 0] } else { RED });
        let image = draw(&prepared("transparente.bmp", &half).unwrap(), 64).unwrap();
        assert!(near(image[(10, 30)], [0x35, 0x2F, 0x2C, 255]) && near(image[(54, 30)], RED), "{:?}", image[(10, 30)]);
    }

    #[test]
    fn only_a_small_jpeg_is_drawn() {
        let wic = start();
        // Ruido puro, lo que peor se comprime: igual entra en lo que se acepta de otro.
        let mut seed = 1u32;
        let mut pixels = vec![0; 512 * 512 * 4];
        for byte in &mut pixels {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            *byte = (seed >> 24) as u8;
        }
        let photo = encode(&wic, &pixels, 512).unwrap();
        assert!(photo.len() < MAX_BYTES, "{} bytes", photo.len());
        assert!(draw(&photo, 32).is_ok());
        assert!(draw(&photo[..200], 32).is_err(), "cortada");
        assert!(draw(&encode(&wic, &vec![90; 600 * 600 * 4], 600).unwrap(), 32).is_err(), "demasiado grande");
        assert!(draw(&bmp(64, 64, |_, _| RED), 32).is_err(), "no es un JPEG");
        assert!(draw(b"hola", 32).is_err());
        assert!(prepared("texto.jpg", b"hola").unwrap_err().to_string().contains("no puede abrir"));
    }
}
