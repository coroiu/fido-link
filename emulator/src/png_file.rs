//! Screenshots.

use std::error::Error;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::Path;

use crate::sim::{lit, lock, Pixels, HEIGHT, WIDTH};

/// Writes the panel as it looks now, at panel size, with the backlight at
/// `percent`.
pub fn write(path: &Path, pixels: &Pixels, percent: u8) -> Result<(), Box<dyn Error>> {
    if let Some(directory) = path.parent() {
        if !directory.as_os_str().is_empty() {
            fs::create_dir_all(directory)?;
        }
    }
    let bytes: Vec<u8> = lock(pixels)
        .iter()
        .map(|&p| lit(p, percent))
        .flat_map(|p| [(p >> 16) as u8, (p >> 8) as u8, p as u8])
        .collect();
    let mut encoder = png::Encoder::new(
        BufWriter::new(File::create(path)?),
        WIDTH as u32,
        HEIGHT as u32,
    );
    encoder.set_color(png::ColorType::Rgb);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&bytes)?;
    writer.finish()?;
    Ok(())
}
