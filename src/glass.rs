use std::{fs, io::Cursor, path::Path};

use anyhow::{Context, Result, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use image::ImageReader;

use crate::render::{MAX_EMBEDDED_BYTES, embeddable_format, read_limited, within_pixel_limit};

pub(crate) fn generate(wallpaper: &Path, output: &Path) -> Result<()> {
    let bytes = read_limited(wallpaper, MAX_EMBEDDED_BYTES)
        .with_context(|| format!("Read {}", wallpaper.display()))?;
    let reader = ImageReader::new(Cursor::new(&bytes)).with_guessed_format()?;
    let format = reader
        .format()
        .filter(|&format| embeddable_format(format))
        .context("Wallpaper must be PNG, JPEG, or WebP")?;
    ensure!(
        within_pixel_limit(reader.into_dimensions()?),
        "Wallpaper exceeds 32 megapixels"
    );
    let template = include_str!("glass.svg");
    let (prefix, suffix) = template
        .split_once("WALLPAPER_URI")
        .context("Missing wallpaper placeholder")?;
    let mime = format.to_mime_type();
    let mut svg = String::with_capacity(template.len() + mime.len() + bytes.len().div_ceil(3) * 4);
    svg.push_str(prefix);
    svg.push_str("data:");
    svg.push_str(mime);
    svg.push_str(";base64,");
    STANDARD.encode_string(&bytes, &mut svg);
    svg.push_str(suffix);
    fs::write(output, svg).with_context(|| format!("Write {}", output.display()))
}
