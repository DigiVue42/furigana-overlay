//! Times text finding and reading: cargo run --release --example bench -- shot.png
use std::time::Instant;

use furigana_overlay::ocr::Ocr;

fn best(mut f: impl FnMut()) -> f32 {
    (0..7).map(|_| { let t = Instant::now(); f(); t.elapsed().as_secs_f32() * 1000.0 }).fold(f32::MAX, f32::min)
}

fn main() -> anyhow::Result<()> {
    let ocr = Ocr::new()?;
    for path in std::env::args().skip(1) {
        let image = image::open(&path)?.to_rgb8();
        let normal = Ocr::detection_scale(image.width(), image.height());
        for scale in [normal, 1.0, 0.75, 0.6, 0.5] {
            let ms = best(|| { ocr.find_lines(&image, scale, false).unwrap(); });
            let rects = ocr.find_lines(&image, scale, false)?;
            let text: Vec<String> = rects.iter().filter_map(|r| ocr.read_line(&image, *r, None).unwrap()).map(|l| l.text()).collect();
            println!("{path} {:?} scale {scale:.2}: find {ms:.0} ms, {} lines, {} chars", image.dimensions(), rects.len(), text.concat().chars().count());
        }
        let rects = ocr.find_lines(&image, normal, false)?;
        println!("read all lines together: {:.0} ms", best(|| { ocr.read_lines(&image, &rects).unwrap(); }));
        println!("read one by one: {:.0} ms", best(|| rects.iter().for_each(|r| { ocr.read_line(&image, *r, None).unwrap(); })));
    }
    Ok(())
}
