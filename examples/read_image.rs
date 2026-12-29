//! Prints what the recogniser sees: cargo run --release --example read_image -- shot.png
use std::time::Instant;

use furigana_overlay::ocr::Ocr;

fn main() -> anyhow::Result<()> {
    let ocr = Ocr::new()?;
    let quick = std::env::args().any(|a| a == "--quick");
    let scale = if quick { Ocr::quick_scale } else { Ocr::detection_scale };
    for path in std::env::args().skip(1).filter(|a| a != "--quick") {
        let image = image::open(&path)?.to_rgb8();
        let start = Instant::now();
        let rects = ocr.find_lines(&image, scale(image.width(), image.height()), false)?;
        println!("{path}: {} lines found in {:?}", rects.len(), start.elapsed());
        let start = Instant::now();
        for (rect, line) in rects.iter().zip(ocr.read_lines(&image, &rects)?) {
            if let Some(line) = line {
                println!("{:4.0},{:4.0} {:4.0}x{:3.0}  {}", rect.x, rect.y, rect.w, rect.h, line.text());
            }
        }
        println!("read in {:?}", start.elapsed());
    }
    Ok(())
}
