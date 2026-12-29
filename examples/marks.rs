//! Draws where furigana would go: cargo run --release --example marks -- in.png out.png
use furigana_overlay::engine::Reader;

fn main() -> anyhow::Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut image = image::open(&args[0])?.to_rgb8();
    let mut reader = Reader::new()?;
    let start = std::time::Instant::now();
    reader.update(&image, "test", |r| {
        if let Some(r) = r {
            println!("{:?}: {} marks", start.elapsed(), r.marks.len());
        }
        true
    })?;
    while !reader.refine(&image)? && start.elapsed().as_secs() < 2 {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    for m in &reader.marks {
        println!("{:<6} {:<8} room {:3.0} {:?}", m.kana, m.lemma, m.room, m.style);
        let k = m.kanji;
        for x in k.x as u32..(k.right() as u32).min(image.width() - 1) {
            image.put_pixel(x, k.y as u32, image::Rgb([255, 0, 0]));
            image.put_pixel(x, (k.bottom() as u32).min(image.height() - 1), image::Rgb([255, 0, 0]));
        }
        for y in k.y as u32..(k.bottom() as u32).min(image.height() - 1) {
            image.put_pixel(k.x as u32, y, image::Rgb([255, 0, 0]));
        }
    }
    for e in reader.settled_words() {
        println!("{}({}) {}", e.lemma, e.reading, e.sentence);
    }
    image.save(&args[1])?;
    Ok(())
}
