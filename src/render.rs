use std::{
    fs::File,
    io::{Cursor, Read},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};

use anyhow::{Context, Result, ensure};
use image::{DynamicImage, ImageDecoder, ImageFormat, ImageReader};
use resvg::{
    tiny_skia::{ColorU8, FilterQuality, IntSize, Pixmap, PixmapPaint, Transform},
    usvg,
};

const MAX_PIXELS: u64 = 32 * 1024 * 1024;
const MAX_SVG_BYTES: usize = 128 * 1024 * 1024;
pub(crate) const MAX_EMBEDDED_BYTES: usize = 64 * 1024 * 1024;

pub(crate) enum Image {
    Svg(Box<usvg::Tree>),
    Raster(Pixmap),
}

pub(crate) fn within_pixel_limit((width, height): (u32, u32)) -> bool {
    width > 0 && height > 0 && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

pub(crate) fn read_limited(path: &Path, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    File::open(path)?
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)?;
    ensure!(bytes.len() <= limit, "File exceeds {} MiB", limit >> 20);
    Ok(bytes)
}

pub(crate) const fn embeddable_format(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
    )
}

fn embedded_pixels(mime: &str, data: &[u8]) -> Option<u64> {
    if data.len() > MAX_EMBEDDED_BYTES {
        return None;
    }
    let reader = ImageReader::new(Cursor::new(data))
        .with_guessed_format()
        .ok()?;
    let format = reader
        .format()
        .filter(|&format| embeddable_format(format))?;
    if mime != format.to_mime_type() && !(format == ImageFormat::Jpeg && mime == "image/jpg") {
        return None;
    }
    let (width, height) = reader.into_dimensions().ok()?;
    within_pixel_limit((width, height)).then(|| u64::from(width) * u64::from(height))
}

impl Image {
    pub(crate) fn pattern() -> Result<Self> {
        Self::svg(include_bytes!("pattern.svg"))
    }

    pub(crate) fn load(path: &Path) -> Result<Self> {
        let image = if path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("svg"))
        {
            read_limited(path, MAX_SVG_BYTES).and_then(|bytes| Self::svg(&bytes))
        } else {
            Self::raster(path)
        };
        image.with_context(|| format!("Decode {}", path.display()))
    }

    fn svg(bytes: &[u8]) -> Result<Self> {
        let text = std::str::from_utf8(bytes).context("SVG must be uncompressed UTF-8")?;
        let resolve_data = usvg::ImageHrefResolver::default_data_resolver();
        let rejected = Arc::new(AtomicBool::new(false));
        let budget = Arc::new(AtomicU64::new(MAX_PIXELS));
        let resolvers = usvg::Resolvers {
            image_href: usvg::ImageHrefResolver {
                resolve_data: Box::new({
                    let rejected = rejected.clone();
                    move |mime, data, options, resolvers| {
                        let allowed = embedded_pixels(mime, &data).is_some_and(|pixels| {
                            budget
                                .try_update(Ordering::Relaxed, Ordering::Relaxed, |left| {
                                    left.checked_sub(pixels)
                                })
                                .is_ok()
                        });
                        if !allowed {
                            rejected.store(true, Ordering::Relaxed);
                            return None;
                        }
                        resolve_data(mime, data, options, resolvers)
                    }
                }),
                resolve_string: Box::new({
                    let rejected = rejected.clone();
                    move |_, _, _| {
                        rejected.store(true, Ordering::Relaxed);
                        None
                    }
                }),
            },
            font: &usvg::FontdbResolver::system(),
        };
        let tree = usvg::Tree::from_str(text, &usvg::Options::default(), &resolvers)?;
        ensure!(
            !rejected.load(Ordering::Relaxed),
            "SVG embeds an unsupported, oversized, or external image"
        );
        Ok(Self::Svg(Box::new(tree)))
    }

    fn raster(path: &Path) -> Result<Self> {
        let decoder = ImageReader::open(path)?
            .with_guessed_format()?
            .into_decoder()?;
        let (width, height) = decoder.dimensions();
        ensure!(
            within_pixel_limit((width, height)),
            "Image exceeds 32 megapixels"
        );
        let mut pixels = DynamicImage::from_decoder(decoder)?.into_rgba8().into_raw();
        for pixel in pixels.as_chunks_mut::<4>().0 {
            let [red, green, blue, alpha] = *pixel;
            if alpha == u8::MAX {
                continue;
            }
            let color = ColorU8::from_rgba(red, green, blue, alpha).premultiply();
            *pixel = [color.red(), color.green(), color.blue(), color.alpha()];
        }
        let size = IntSize::from_wh(width, height).context("Invalid image size")?;
        Ok(Self::Raster(
            Pixmap::from_vec(pixels, size).context("Invalid image buffer")?,
        ))
    }

    pub(crate) fn size(&self) -> (u32, u32) {
        match self {
            Self::Svg(tree) => {
                let size = tree.size().to_int_size();
                (size.width(), size.height())
            }
            Self::Raster(pixmap) => (pixmap.width(), pixmap.height()),
        }
    }

    pub(crate) fn render(&self, width: u32, height: u32) -> Result<Vec<u32>> {
        let mut surface = Pixmap::new(width, height).context("Invalid overlay surface")?;
        let mut target = surface.as_mut();
        let (width, height) = (width as f32, height as f32);
        match self {
            Self::Svg(tree) => resvg::render(
                tree,
                Transform::from_scale(width / tree.size().width(), height / tree.size().height()),
                &mut target,
            ),
            Self::Raster(pixmap) => target.draw_pixmap(
                0,
                0,
                pixmap.as_ref(),
                &PixmapPaint {
                    quality: FilterQuality::Bicubic,
                    ..Default::default()
                },
                Transform::from_scale(
                    width / pixmap.width() as f32,
                    height / pixmap.height() as f32,
                ),
                None,
            ),
        }
        Ok(surface
            .pixels()
            .iter()
            .map(|pixel| u32::from_be_bytes([0, pixel.red(), pixel.green(), pixel.blue()]))
            .collect())
    }
}
