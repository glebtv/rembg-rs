use crate::error::RembgError;
use image::DynamicImage;
use oxipng::{Options, StripChunks, optimize_from_memory};

pub fn compress_png(image: &DynamicImage) -> Result<Vec<u8>, RembgError> {
    // 1) RGBA8
    let rgba = image.to_rgba8();
    let (w, h) = rgba.dimensions();

    // 2) Подготовить Vec<libimgquant::RGBA>
    let raw = rgba.as_raw(); // &[u8] RGBA
    let mut pixels = Vec::with_capacity((w * h) as usize);
    for px in raw.as_chunks::<4>().0 {
        pixels.push(libimgquant::RGBA {
            r: px[0],
            g: px[1],
            b: px[2],
            a: px[3],
        });
    }

    // 3) Квантование (TinyPNG-стайл)
    let mut attr = libimgquant::Attributes::new();
    attr.set_quality(60, 100)?; // перцептуальное качество (0..100)
    attr.set_speed(3)?; // 1 — лучше/медленнее, 10 — быстрее/хуже
    let mut img = attr.new_image(pixels, w as usize, h as usize, 0.0)?; // 0.0 = sRGB
    let mut qres = attr.quantize(&mut img)?; // генерим палитру

    // 4) Получить палитру и индексный буфер
    let (palette, indexed) = qres.remapped(&mut img)?; // (Vec<RGBA>, Vec<u8>)

    // 5) Собрать палеточный PNG (PLTE + tRNS)
    let mut pal_png = Vec::new();
    {
        let mut enc = png::Encoder::new(&mut pal_png, w, h);
        enc.set_color(png::ColorType::Indexed);
        enc.set_depth(png::BitDepth::Eight);

        let mut plte = Vec::with_capacity(3 * palette.len());
        let mut trns = Vec::with_capacity(palette.len());
        for p in &palette {
            plte.extend_from_slice(&[p.r, p.g, p.b]);
            trns.push(p.a);
        }
        enc.set_palette(plte);
        enc.set_trns(trns);

        let mut writer = enc.write_header()?;
        writer.write_image_data(&indexed)?; // ждёт &[u8] индексов (1 байт/пиксель)
        writer.finish()?;
    }

    // 6) Lossless-оптимизация контейнера PNG (oxipng + zopfli)
    let mut opt = Options::from_preset(4);
    opt.strip = StripChunks::Safe;
    opt.optimize_alpha = true;
    let optimized = optimize_from_memory(&pal_png, &opt)?;

    Ok(optimized)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{DynamicImage, Rgba, RgbaImage};

    #[test]
    fn quantizes_rgba_to_indexed_palette_png_with_alpha() {
        // 128x128 opaque colored disc with a translucent ring on a transparent
        // background. Large enough that oxipng keeps the indexed encoding.
        let (w, h) = (128u32, 128u32);
        let mut img = RgbaImage::new(w, h);
        for y in 0..h {
            for x in 0..w {
                let dx = x as f32 - 63.5;
                let dy = y as f32 - 63.5;
                let d = (dx * dx + dy * dy).sqrt();
                let px = if d <= 45.0 {
                    Rgba([(x * 2).min(255) as u8, (y * 2).min(255) as u8, 180, 255])
                } else if d <= 52.0 {
                    Rgba([100, 120, 140, 128])
                } else {
                    Rgba([0, 0, 0, 0])
                };
                img.put_pixel(x, y, px);
            }
        }

        let out = compress_png(&DynamicImage::ImageRgba8(img)).unwrap();

        // Container stays an 8-bit palette PNG with a tRNS chunk.
        let decoder = png::Decoder::new(std::io::Cursor::new(&out));
        let reader = decoder.read_info().unwrap();
        assert_eq!(
            reader.output_color_type(),
            (png::ColorType::Indexed, png::BitDepth::Eight)
        );
        let info = reader.info();
        assert_eq!((info.width, info.height), (w, h));
        assert!(
            info.trns.as_ref().is_some_and(|trns| trns.contains(&0)),
            "palette must keep at least one fully transparent entry"
        );

        // Transparency survives round-trip: corner transparent, disc opaque.
        let decoded = image::load_from_memory(&out).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (w, h));
        assert_eq!(decoded.get_pixel(0, 0)[3], 0);
        assert!(decoded.get_pixel(64, 64)[3] >= 250);
    }
}
