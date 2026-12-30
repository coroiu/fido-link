//! Writes the key unit screens as PNG files at panel size, to look at without
//! a board. `cargo run --example render [directory]`

use std::error::Error;
use std::fs::{self, File};
use std::io::BufWriter;
use std::path::{Path, PathBuf};

use key_unit_logic::scene::{Frame, Scene, HEIGHT, SCALE, WIDTH};

/// Scene, tick and file name.
const SHOTS: [(Scene, u32, &str); 5] = [
    (Scene::Searching, 12, "1-searching"),
    (Scene::Relaying, 16, "2-request"),
    (Scene::Relaying, 52, "3-reply"),
    (Scene::Touch, 0, "4-touch"),
    (Scene::Done, 6, "5-done"),
];
/// Space between the screens of the overview.
const GAP: usize = 24;
const PANEL_WIDTH: usize = WIDTH * SCALE;
const PANEL_HEIGHT: usize = HEIGHT * SCALE;

fn main() -> Result<(), Box<dyn Error>> {
    let directory = std::env::args_os()
        .nth(1)
        .map_or_else(|| PathBuf::from("target/screens"), PathBuf::from);
    fs::create_dir_all(&directory)?;

    let sheet_width = SHOTS.len() * (PANEL_WIDTH + GAP) + GAP;
    let sheet_height = PANEL_HEIGHT + 2 * GAP;
    let mut sheet = vec![0x60; sheet_width * sheet_height * 3];
    let mut frame = Frame::new();
    for (i, (scene, tick, name)) in SHOTS.into_iter().enumerate() {
        frame.render(scene, tick);
        let pixels = scaled(&frame);
        let path = directory.join(format!("{name}.png"));
        write_png(&path, PANEL_WIDTH, &pixels)?;
        println!("{}", path.display());

        let left = GAP + i * (PANEL_WIDTH + GAP);
        for (y, row) in pixels.chunks(PANEL_WIDTH * 3).enumerate() {
            let start = ((GAP + y) * sheet_width + left) * 3;
            sheet[start..start + row.len()].copy_from_slice(row);
        }
    }
    let path = directory.join("all.png");
    write_png(&path, sheet_width, &sheet)?;
    println!("{}", path.display());
    Ok(())
}

/// The frame as RGB bytes at panel size.
fn scaled(frame: &Frame) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(PANEL_WIDTH * PANEL_HEIGHT * 3);
    for y in 0..PANEL_HEIGHT {
        for x in 0..PANEL_WIDTH {
            let (r, g, b) = frame.row(y / SCALE)[x / SCALE].rgb();
            pixels.extend([r, g, b]);
        }
    }
    pixels
}

fn write_png(path: &Path, width: usize, pixels: &[u8]) -> Result<(), Box<dyn Error>> {
    let height = pixels.len() / 3 / width;
    let file = BufWriter::new(File::create(path)?);
    let mut encoder = png::Encoder::new(file, width as u32, height as u32);
    encoder.set_color(png::ColorType::Rgb);
    encoder.write_header()?.write_image_data(pixels)?;
    Ok(())
}
