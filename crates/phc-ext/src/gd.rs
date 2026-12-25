//! Real JPEG/PNG/GIF/WebP via the `image` crate so Drupal image styles can
//! resample, not merely `extension_loaded('gd')`.

use crate::{NativeResult, arg_int, arg_str, arr_val};
use image::{DynamicImage, GenericImage, GenericImageView, ImageFormat, imageops::FilterType};
use phc_value::{PhpArray, PhpValue};
use phc_vm::{CallContext, ClassDef, ExtensionRegistry, PhpResource, RequestIsolate};
use std::any::Any;
use std::io::{Cursor, Seek, SeekFrom, Write};
use std::path::Path;

struct GdImage {
    image: DynamicImage,
    blend: bool,
    save_alpha: bool,
}

impl PhpResource for GdImage {
    fn estimated_bytes(&self) -> usize {
        let (w, h) = (self.image.width() as usize, self.image.height() as usize);
        w.saturating_mul(h).saturating_mul(4)
    }
    fn resource_type(&self) -> &'static str {
        "gd"
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
}

pub fn register(reg: &mut ExtensionRegistry) {
    let fns: &[(&str, phc_vm::NativeFn)] = &[
        ("imagecreatefromstring", from_string),
        ("imagecreatefromjpeg", from_file(ImageFormat::Jpeg)),
        ("imagecreatefrompng", from_file(ImageFormat::Png)),
        ("imagecreatefromgif", from_file(ImageFormat::Gif)),
        ("imagecreatefromwebp", from_file(ImageFormat::WebP)),
        ("imagecreatetruecolor", create_truecolor),
        ("imagejpeg", save_jpeg),
        ("imagepng", save_png),
        ("imagegif", save_gif),
        ("imagewebp", save_webp),
        ("imagesx", |iso, ctx| dim(iso, ctx, true)),
        ("imagesy", |iso, ctx| dim(iso, ctx, false)),
        ("imagedestroy", destroy),
        ("imagecopyresampled", copy_resampled),
        ("getimagesize", getimagesize),
        ("getimagesizefromstring", getimagesize_from_string),
        ("image_type_to_mime_type", image_type_to_mime),
        ("image_type_to_extension", image_type_to_extension),
        ("imagecolorallocate", |iso, ctx| allocate(iso, ctx, false)),
        ("imagefilledrectangle", |iso, ctx| fill(iso, ctx, true)),
        ("imagefill", |iso, ctx| fill(iso, ctx, false)),
        ("gd_info", gd_info),
        ("imagetypes", imagetypes),
        ("imagealphablending", image_alpha_blending),
        ("imagesavealpha", image_save_alpha),
        ("imagecolorallocatealpha", |iso, ctx| {
            allocate(iso, ctx, true)
        }),
        ("imagerotate", image_rotate),
    ];
    for (n, f) in fns {
        reg.register_function(n, *f);
    }
    // Bit flags for imagetypes() / WP_Image_Editor_GD::supports_mime_type().
    for (name, value) in [
        ("IMG_GIF", 1),
        ("IMG_JPG", 2),
        ("IMG_JPEG", 2),
        ("IMG_PNG", 4),
        ("IMG_WBMP", 8),
        ("IMG_XPM", 16),
        ("IMG_WEBP", 32),
        ("IMG_BMP", 64),
        ("IMG_TGA", 128),
        ("IMG_AVIF", 256),
    ] {
        reg.register_constant(name, PhpValue::Int(value));
    }
    // getimagesize() / image_type_to_mime_type() type ids.
    for (name, value) in [
        ("IMAGETYPE_GIF", 1),
        ("IMAGETYPE_JPEG", 2),
        ("IMAGETYPE_JPEG2000", 9),
        ("IMAGETYPE_PNG", 3),
        ("IMAGETYPE_SWF", 4),
        ("IMAGETYPE_PSD", 5),
        ("IMAGETYPE_BMP", 6),
        ("IMAGETYPE_TIFF_II", 7),
        ("IMAGETYPE_TIFF_MM", 8),
        ("IMAGETYPE_JPC", 9),
        ("IMAGETYPE_JP2", 10),
        ("IMAGETYPE_JPX", 11),
        ("IMAGETYPE_JB2", 12),
        ("IMAGETYPE_SWC", 13),
        ("IMAGETYPE_IFF", 14),
        ("IMAGETYPE_WBMP", 15),
        ("IMAGETYPE_XBM", 16),
        ("IMAGETYPE_ICO", 17),
        ("IMAGETYPE_WEBP", 18),
        ("IMAGETYPE_AVIF", 19),
        ("IMAGETYPE_UNKNOWN", 0),
        ("IMAGETYPE_COUNT", 20),
    ] {
        reg.register_constant(name, PhpValue::Int(value));
    }
    let mut gd = ClassDef::new("GdImage");
    gd.add_native_method("__construct", |iso, _, _| {
        Err(iso.throw_error(
            "Error",
            "Use an image creation function to create a GdImage",
        ))
    });
    reg.register_class(gd);
}

/// Supported GD output/input bitfield (`IMG_GIF | IMG_JPG | IMG_PNG | IMG_WEBP`).
fn imagetypes(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::Int(1 | 2 | 4 | 32))
}

fn wrap(iso: &mut RequestIsolate, image: DynamicImage) -> NativeResult {
    let id = iso.create_object("gdimage")?;
    let rid = iso.resources.insert(GdImage {
        image,
        blend: true,
        save_alpha: false,
    });
    if let Some(o) = iso.arena.get_mut(id) {
        o.set_native_resource(Some(rid));
    }
    Ok(PhpValue::Object(id))
}

fn state_mut<'a>(iso: &'a mut RequestIsolate, v: &PhpValue) -> Option<&'a mut GdImage> {
    let PhpValue::Object(id) = *v else {
        return None;
    };
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast_mut::<GdImage>(rid)
}

fn img<'a>(iso: &'a RequestIsolate, v: &PhpValue) -> Option<&'a DynamicImage> {
    let PhpValue::Object(id) = *v else {
        return None;
    };
    let rid = iso.arena.get(id)?.native_resource()?;
    iso.resources.get_downcast::<GdImage>(rid).map(|g| &g.image)
}

const MAX_IMAGE_SIDE: u32 = 8192;
const MAX_IMAGE_INPUT: usize = 32 * 1024 * 1024;

// Metadata queries must never instantiate a decoder: PNG ancillary chunks can
// contain compressed profiles/text whose expansion precedes pixel decoding.
fn header(bytes: &[u8]) -> Option<(ImageFormat, u32, u32)> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        if bytes.get(8..16)? != b"\0\0\0\rIHDR" {
            return None;
        }
        bytes.get(..33)?;
        let w = u32::from_be_bytes(bytes.get(16..20)?.try_into().ok()?);
        let h = u32::from_be_bytes(bytes.get(20..24)?.try_into().ok()?);
        return (w > 0 && h > 0).then_some((ImageFormat::Png, w, h));
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        bytes.get(..13)?;
        let w = u16::from_le_bytes(bytes.get(6..8)?.try_into().ok()?) as u32;
        let h = u16::from_le_bytes(bytes.get(8..10)?.try_into().ok()?) as u32;
        return (w > 0 && h > 0).then_some((ImageFormat::Gif, w, h));
    }
    // RIFF....WEBP with VP8 / VP8L / VP8X payload.
    if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
        let chunk = bytes.get(12..16)?;
        if chunk == b"VP8 " {
            let w = (u16::from_le_bytes(bytes.get(26..28)?.try_into().ok()?) as u32) & 0x3fff;
            let h = (u16::from_le_bytes(bytes.get(28..30)?.try_into().ok()?) as u32) & 0x3fff;
            return (w > 0 && h > 0).then_some((ImageFormat::WebP, w, h));
        }
        if chunk == b"VP8L" {
            let b0 = *bytes.get(21)?;
            let b1 = *bytes.get(22)?;
            let b2 = *bytes.get(23)?;
            let b3 = *bytes.get(24)?;
            let w = (u32::from(b0) | (u32::from(b1 & 0x3f) << 8)) + 1;
            let h =
                ((u32::from(b1 & 0xc0) >> 6) | (u32::from(b2) << 2) | (u32::from(b3 & 0x0f) << 10))
                    + 1;
            return (w > 0 && h > 0).then_some((ImageFormat::WebP, w, h));
        }
        if chunk == b"VP8X" {
            let w = (u32::from_le_bytes([*bytes.get(24)?, *bytes.get(25)?, *bytes.get(26)?, 0])
                & 0xff_ffff)
                + 1;
            let h = (u32::from_le_bytes([*bytes.get(27)?, *bytes.get(28)?, *bytes.get(29)?, 0])
                & 0xff_ffff)
                + 1;
            return (w > 0 && h > 0).then_some((ImageFormat::WebP, w, h));
        }
    }
    if !bytes.starts_with(b"\xff\xd8") {
        return None;
    }
    let mut pos = 2usize;
    while pos < bytes.len() {
        if *bytes.get(pos)? != 0xff {
            return None;
        }
        while bytes.get(pos) == Some(&0xff) {
            pos += 1;
        }
        let marker = *bytes.get(pos)?;
        pos += 1;
        if marker == 0xd9 || marker == 0xda {
            return None;
        }
        if marker == 0x01 || (0xd0..=0xd7).contains(&marker) {
            continue;
        }
        let len = u16::from_be_bytes(bytes.get(pos..pos + 2)?.try_into().ok()?) as usize;
        if len < 2 {
            return None;
        }
        let end = pos.checked_add(len)?;
        let segment = bytes.get(pos..end)?;
        if matches!(marker, 0xc0..=0xc3 | 0xc5..=0xc7 | 0xc9..=0xcb | 0xcd..=0xcf) {
            let h = u16::from_be_bytes(segment.get(3..5)?.try_into().ok()?) as u32;
            let w = u16::from_be_bytes(segment.get(5..7)?.try_into().ok()?) as u32;
            return (w > 0 && h > 0).then_some((ImageFormat::Jpeg, w, h));
        }
        pos = end;
    }
    None
}
fn pixel_budget(iso: &RequestIsolate, w: u32, h: u32, bytes_per_pixel: usize) -> Option<usize> {
    if w == 0 || h == 0 || w > MAX_IMAGE_SIDE || h > MAX_IMAGE_SIDE {
        return None;
    }
    let bytes = (w as usize)
        .checked_mul(h as usize)?
        .checked_mul(bytes_per_pixel)?;
    (bytes <= iso.remaining_memory().saturating_div(2)).then_some(bytes)
}

fn decode_image(
    iso: &mut RequestIsolate,
    bytes: &[u8],
    format: Option<ImageFormat>,
) -> Option<DynamicImage> {
    iso.check_native_budget().ok()?;
    if bytes.len() > MAX_IMAGE_INPUT.min(iso.remaining_memory().saturating_div(4)) {
        return None;
    }
    let (actual, w, h) = header(bytes)?;
    if format.is_some_and(|expected| expected != actual) {
        return None;
    }
    let allocation = pixel_budget(iso, w, h, 16)?;
    iso.reserve_native(allocation.saturating_mul(2)).ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_SIDE);
    limits.max_image_height = Some(MAX_IMAGE_SIDE);
    limits.max_alloc = Some(iso.remaining_memory().saturating_div(2) as u64);
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), actual);
    reader.limits(limits);
    reader.decode().ok()
}

fn from_string(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let bytes = crate::arg_bytes(iso, ctx, 0)?;
    match decode_image(iso, &bytes, None) {
        Some(im) => wrap(iso, im),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn from_file(fmt: ImageFormat) -> phc_vm::NativeFn {
    match fmt {
        ImageFormat::Jpeg => from_jpeg,
        ImageFormat::Png => from_png,
        ImageFormat::WebP => from_webp,
        _ => from_gif,
    }
}

fn from_jpeg(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    load_path(iso, ctx, ImageFormat::Jpeg)
}
fn from_png(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    load_path(iso, ctx, ImageFormat::Png)
}
fn from_gif(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    load_path(iso, ctx, ImageFormat::Gif)
}
fn from_webp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    load_path(iso, ctx, ImageFormat::WebP)
}

fn load_path(iso: &mut RequestIsolate, ctx: &mut CallContext, fmt: ImageFormat) -> NativeResult {
    let path = arg_str(iso, ctx, 0)?;
    let bytes = iso
        .sandbox
        .fs_read(
            Path::new(&path),
            MAX_IMAGE_INPUT.min(iso.remaining_memory().saturating_div(4)),
        )
        .unwrap_or_default();
    match decode_image(iso, &bytes, Some(fmt)) {
        Some(im) => wrap(iso, im),
        None => Ok(PhpValue::Bool(false)),
    }
}

fn create_truecolor(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let (Ok(w), Ok(h)) = (
        u32::try_from(arg_int(ctx, 0, 1)),
        u32::try_from(arg_int(ctx, 1, 1)),
    ) else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(bytes) = pixel_budget(iso, w, h, 4) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.reserve_native(bytes)?;
    wrap(
        iso,
        DynamicImage::ImageRgba8(image::RgbaImage::from_pixel(
            w,
            h,
            image::Rgba([0, 0, 0, 255]),
        )),
    )
}

struct ImageOutput {
    cursor: Cursor<Vec<u8>>,
    cap: usize,
}
impl Write for ImageOutput {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        let end = self
            .cursor
            .position()
            .checked_add(bytes.len() as u64)
            .filter(|end| *end <= self.cap as u64)
            .ok_or_else(|| std::io::Error::other("Image output budget exceeded"))?;
        let _ = end;
        self.cursor.write(bytes)
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
impl Seek for ImageOutput {
    fn seek(&mut self, position: SeekFrom) -> std::io::Result<u64> {
        self.cursor.seek(position)
    }
}
fn encode(im: &DynamicImage, fmt: ImageFormat, cap: usize) -> Option<Vec<u8>> {
    let mut buf = ImageOutput {
        cursor: Cursor::new(Vec::new()),
        cap,
    };
    im.write_to(&mut buf, fmt).ok()?;
    Some(buf.cursor.into_inner())
}

fn save_to(iso: &mut RequestIsolate, ctx: &mut CallContext, fmt: ImageFormat) -> NativeResult {
    let Some(im) = img(iso, &ctx.arg_or_null(0)) else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(allocation) = pixel_budget(iso, im.width(), im.height(), 16) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.reserve_native(allocation)?;
    let cap = MAX_IMAGE_INPUT.min(iso.remaining_memory().saturating_div(4));
    let state = state_mut(iso, &ctx.arg_or_null(0)).expect("image exists");
    let opaque;
    let im = if !state.save_alpha && fmt == ImageFormat::Png {
        opaque = DynamicImage::ImageRgb8(state.image.to_rgb8());
        &opaque
    } else {
        &state.image
    };
    let Some(bytes) = encode(im, fmt, cap) else {
        return Ok(PhpValue::Bool(false));
    };
    match ctx.arg(1) {
        None | Some(PhpValue::Null) => {
            iso.output.write_bytes(&bytes);
            Ok(PhpValue::Bool(true))
        }
        Some(v) => {
            let path = v.to_php_string();
            match iso.sandbox.fs_write(Path::new(&path), &bytes) {
                Ok(()) => Ok(PhpValue::Bool(true)),
                Err(_) => Ok(PhpValue::Bool(false)),
            }
        }
    }
}

fn save_jpeg(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    save_to(iso, ctx, ImageFormat::Jpeg)
}
fn save_png(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    save_to(iso, ctx, ImageFormat::Png)
}
fn save_gif(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    save_to(iso, ctx, ImageFormat::Gif)
}
fn save_webp(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    save_to(iso, ctx, ImageFormat::WebP)
}

fn dim(iso: &mut RequestIsolate, ctx: &mut CallContext, width: bool) -> NativeResult {
    Ok(img(iso, &ctx.arg_or_null(0))
        .map(|im| PhpValue::Int(if width { im.width() } else { im.height() } as i64))
        .unwrap_or(PhpValue::Bool(false)))
}

fn destroy(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    if let PhpValue::Object(id) = ctx.arg_or_null(0)
        && let Some(rid) = iso.arena.get(id).and_then(|o| o.native_resource())
    {
        iso.resources.remove(rid);
        if let Some(o) = iso.arena.get_mut(id) {
            o.set_native_resource(None);
        }
    }
    Ok(PhpValue::Bool(true))
}

fn copy_resampled(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let dst = ctx.arg_or_null(0);
    let src = ctx.arg_or_null(1);
    let dx = arg_int(ctx, 2, 0).max(0) as u32;
    let dy = arg_int(ctx, 3, 0).max(0) as u32;
    let sx = arg_int(ctx, 4, 0).max(0) as u32;
    let sy = arg_int(ctx, 5, 0).max(0) as u32;
    let (Ok(dw), Ok(dh)) = (
        u32::try_from(arg_int(ctx, 6, 0)),
        u32::try_from(arg_int(ctx, 7, 0)),
    ) else {
        return Ok(PhpValue::Bool(false));
    };
    let Some(bytes) = pixel_budget(iso, dw, dh, 16) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.reserve_native(bytes.saturating_mul(2))?;
    let sw = arg_int(ctx, 8, 0).max(1) as u32;
    let sh = arg_int(ctx, 9, 0).max(1) as u32;
    let Some(source_image) = img(iso, &src) else {
        return Ok(PhpValue::Bool(false));
    };
    if sx >= source_image.width() || sy >= source_image.height() {
        return Ok(PhpValue::Bool(false));
    }
    let (cw, ch) = (
        sw.min(source_image.width() - sx),
        sh.min(source_image.height() - sy),
    );
    let Some(crop_bytes) = pixel_budget(iso, cw, ch, 16) else {
        return Ok(PhpValue::Bool(false));
    };
    iso.reserve_native(crop_bytes)?;
    let cropped = {
        let Some(src_im) = img(iso, &src) else {
            return Ok(PhpValue::Bool(false));
        };
        src_im.crop_imm(
            sx,
            sy,
            sw.min(src_im.width().saturating_sub(sx)),
            sh.min(src_im.height().saturating_sub(sy)),
        )
    };
    let resized = cropped.resize_exact(dw, dh, FilterType::Triangle);
    let Some(dest) = state_mut(iso, &dst) else {
        return Ok(PhpValue::Bool(false));
    };
    if dest.blend {
        image::imageops::overlay(&mut dest.image, &resized, dx as i64, dy as i64);
    } else {
        image::imageops::replace(&mut dest.image, &resized, dx as i64, dy as i64);
    }
    Ok(PhpValue::Bool(true))
}

fn size_info(bytes: &[u8]) -> Option<PhpArray> {
    if bytes.len() > MAX_IMAGE_INPUT {
        return None;
    }
    let (fmt, width, height) = header(bytes)?;
    let (kind, mime) = match fmt {
        ImageFormat::Jpeg => (2i64, "image/jpeg"),
        ImageFormat::Png => (3, "image/png"),
        ImageFormat::Gif => (1, "image/gif"),
        ImageFormat::WebP => (18, "image/webp"),
        _ => (0, "application/octet-stream"),
    };
    let mut a = PhpArray::new();
    a.insert(0, PhpValue::Int(width as i64));
    a.insert(1, PhpValue::Int(height as i64));
    a.insert(2, PhpValue::Int(kind));
    a.insert("mime", PhpValue::from_string(mime));
    a.insert(
        3,
        PhpValue::from_string(format!("width=\"{width}\" height=\"{height}\"")),
    );
    Some(a)
}

fn getimagesize(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let path = arg_str(iso, ctx, 0)?;
    let bytes = iso
        .sandbox
        .fs_read(
            Path::new(&path),
            MAX_IMAGE_INPUT.min(iso.remaining_memory().saturating_div(4)),
        )
        .unwrap_or_default();
    Ok(size_info(&bytes)
        .map(arr_val)
        .unwrap_or(PhpValue::Bool(false)))
}

fn getimagesize_from_string(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let bytes = crate::arg_bytes(iso, ctx, 0)?;
    Ok(size_info(&bytes)
        .map(arr_val)
        .unwrap_or(PhpValue::Bool(false)))
}

fn image_type_to_mime(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    Ok(PhpValue::from_string(match arg_int(ctx, 0, 0) {
        1 => "image/gif",
        2 => "image/jpeg",
        3 => "image/png",
        18 => "image/webp",
        _ => "application/octet-stream",
    }))
}

/// PHP `image_type_to_extension($type, $include_dot = true)`.
fn image_type_to_extension(_iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(ext) = (match arg_int(ctx, 0, 0) {
        1 => Some("gif"),
        2 => Some("jpeg"),
        3 => Some("png"),
        6 => Some("bmp"),
        15 => Some("wbmp"),
        16 => Some("xbm"),
        17 => Some("ico"),
        18 => Some("webp"),
        19 => Some("avif"),
        _ => None,
    }) else {
        return Ok(PhpValue::Bool(false));
    };
    let include_dot = match ctx.arg(1) {
        None => true,
        Some(v) => v.is_truthy(),
    };
    Ok(PhpValue::from_string(if include_dot {
        format!(".{ext}")
    } else {
        ext.to_string()
    }))
}

fn gd_info(_iso: &mut RequestIsolate, _ctx: &mut CallContext) -> NativeResult {
    let mut a = PhpArray::new();
    a.insert(
        "GD Version",
        PhpValue::from_string("bundled (phc image crate)"),
    );
    a.insert("JPEG Support", PhpValue::Bool(true));
    a.insert("PNG Support", PhpValue::Bool(true));
    a.insert("GIF Read Support", PhpValue::Bool(true));
    a.insert("GIF Create Support", PhpValue::Bool(true));
    a.insert("WebP Support", PhpValue::Bool(true));
    a.insert("FreeType Support", PhpValue::Bool(false));
    Ok(arr_val(a))
}

fn image_alpha_blending(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(state) = state_mut(iso, &ctx.arg_or_null(0)) else {
        return Ok(PhpValue::Bool(false));
    };
    state.blend = crate::arg_bool(ctx, 1, true);
    Ok(PhpValue::Bool(true))
}

fn image_save_alpha(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(state) = state_mut(iso, &ctx.arg_or_null(0)) else {
        return Ok(PhpValue::Bool(false));
    };
    state.save_alpha = crate::arg_bool(ctx, 1, true);
    Ok(PhpValue::Bool(true))
}

fn allocate(iso: &mut RequestIsolate, ctx: &CallContext, alpha: bool) -> NativeResult {
    let (name, count) = if alpha {
        ("imagecolorallocatealpha", 5)
    } else {
        ("imagecolorallocate", 4)
    };
    if ctx.args.len() != count {
        return Err(iso.throw_error(
            "ArgumentCountError",
            &format!(
                "{name}() expects exactly {count} arguments, {} given",
                ctx.args.len()
            ),
        ));
    }
    if img(iso, &ctx.args[0]).is_none() {
        return Err(iso.throw_error(
            "TypeError",
            &format!(
                "{name}(): Argument #1 ($image) must be of type GdImage, {} given",
                ctx.args[0].type_name()
            ),
        ));
    }
    let mut color = 0;
    for (i, (channel, shift)) in [("red", 16), ("green", 8), ("blue", 0), ("alpha", 24)]
        .into_iter()
        .take(count - 1)
        .enumerate()
    {
        let arg = &ctx.args[i + 1];
        let max = if shift == 24 { 127 } else { 255 };
        if !matches!(arg, PhpValue::Int(_))
            && (ctx.strict_types
                || match arg {
                    PhpValue::Bool(_) | PhpValue::Float(_) | PhpValue::Null => false,
                    PhpValue::String(s) => !s
                        .as_str()
                        .unwrap_or_default()
                        .trim()
                        .parse::<f64>()
                        .is_ok_and(f64::is_finite),
                    _ => true,
                })
        {
            return Err(iso.throw_error(
                "TypeError",
                &format!(
                    "{name}(): Argument #{} (${channel}) must be of type int, {} given",
                    i + 2,
                    arg.type_name()
                ),
            ));
        }
        let v = arg.to_int();
        if !(0..=max).contains(&v) {
            return Err(iso.throw_error(
                "ValueError",
                &format!(
                    "{name}(): Argument #{} (${channel}) must be between 0 and {max} (inclusive)",
                    i + 2
                ),
            ));
        }
        color |= v << shift;
    }
    Ok(PhpValue::Int(color))
}

fn fill(iso: &mut RequestIsolate, ctx: &CallContext, rectangle: bool) -> NativeResult {
    let handle = ctx.arg_or_null(0);
    let Some((w, h)) = img(iso, &handle).map(GenericImageView::dimensions) else {
        return Ok(PhpValue::Bool(false));
    };
    let (x, y) = (arg_int(ctx, 1, 0), arg_int(ctx, 2, 0));
    let color = arg_int(ctx, if rectangle { 5 } else { 3 }, 0);
    let mut pixel = image::Rgba([
        (color >> 16) as u8,
        (color >> 8) as u8,
        color as u8,
        255 - (((color >> 24) & 127) * 255 / 127) as u8,
    ]);
    if rectangle {
        let (x2, y2) = (arg_int(ctx, 3, 0), arg_int(ctx, 4, 0));
        let state = state_mut(iso, &handle).unwrap();
        let image = &mut state.image;
        for row in y.min(y2).max(0)..=y.max(y2).min(i64::from(h) - 1) {
            for col in x.min(x2).max(0)..=x.max(x2).min(i64::from(w) - 1) {
                if state.blend {
                    use image::Pixel;
                    let mut background = image.get_pixel(col as u32, row as u32);
                    background.blend(&pixel);
                    image.put_pixel(col as u32, row as u32, background);
                } else {
                    image.put_pixel(col as u32, row as u32, pixel);
                }
            }
        }
    } else if (0..i64::from(w)).contains(&x) && (0..i64::from(h)).contains(&y) {
        let (x, y) = (x as u32, y as u32);
        let old = img(iso, &handle).unwrap().get_pixel(x, y);
        if state_mut(iso, &handle).unwrap().blend {
            use image::Pixel;
            let mut background = old;
            background.blend(&pixel);
            pixel = background;
        }
        if old != pixel {
            // Mark on enqueue so at most one entry per pixel is needed.
            let n = w as usize * h as usize;
            iso.reserve_native(n * 4)?;
            let mut stack = Vec::with_capacity(n);
            let state = state_mut(iso, &handle).unwrap();
            let image = &mut state.image;
            image.put_pixel(x, y, pixel);
            if image.get_pixel(x, y) == old {
                return Ok(PhpValue::Bool(true));
            }
            stack.push(y * w + x);
            while let Some(pos) = stack.pop() {
                let (x, y) = (pos % w, pos / w);
                for (a, b) in [
                    (x.wrapping_sub(1), y),
                    (x + 1, y),
                    (x, y.wrapping_sub(1)),
                    (x, y + 1),
                ] {
                    if a < w && b < h && image.get_pixel(a, b) == old {
                        image.put_pixel(a, b, pixel);
                        stack.push(b * w + a);
                    }
                }
            }
        }
    }
    Ok(PhpValue::Bool(true))
}

fn image_rotate(iso: &mut RequestIsolate, ctx: &mut CallContext) -> NativeResult {
    let Some(src) = ctx.arg(0).and_then(|v| img(iso, v)).cloned() else {
        return Ok(PhpValue::Bool(false));
    };
    let angle = crate::arg_float(ctx, 1, 0.0);
    // PHP imagerotate rotates counter-clockwise by `angle` degrees.
    let norm = ((angle % 360.0) + 360.0) % 360.0;
    let rotated = if (norm - 90.0).abs() < 1e-6 {
        DynamicImage::ImageRgba8(image::imageops::rotate270(&src.to_rgba8()))
    } else if (norm - 180.0).abs() < 1e-6 {
        DynamicImage::ImageRgba8(image::imageops::rotate180(&src.to_rgba8()))
    } else if (norm - 270.0).abs() < 1e-6 {
        DynamicImage::ImageRgba8(image::imageops::rotate90(&src.to_rgba8()))
    } else if norm == 0.0 {
        src
    } else {
        return Ok(PhpValue::Bool(false));
    };
    wrap(iso, rotated)
}
