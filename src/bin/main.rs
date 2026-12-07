use clap::Parser;
use image::{DynamicImage, open};
use rembg_rs::cli::cli::{Args, Commands, EraseTextArgs, RemoveBgArgs};
use rembg_rs::compress_png::compress_png;
use rembg_rs::inpaint::hints::Hints;
use rembg_rs::inpaint::masks::MaskMode;
use rembg_rs::inpaint::model::InpaintModel;
use rembg_rs::inpaint::{EraseOptions, Quality, erase_text};
use rembg_rs::manager::ModelManager;
use rembg_rs::options::RemovalOptionsBuilder;
use rembg_rs::rembg::rembg;
use std::path::Path;
use std::process;

fn main() {
    let args = Args::parse();

    match args.command {
        Commands::RemoveBg(args) => run_remove_bg(&args),

        Commands::EraseText(args) => run_erase_text(&args),

        #[cfg(feature = "download")]
        Commands::DownloadModels(args) => {
            if let Err(e) = rembg_rs::models::download::download_models(&args) {
                eprintln!("❌ {}", e);
                process::exit(1);
            }
        }
    }
}

fn run_remove_bg(args: &RemoveBgArgs) {
    println!("🎨 rembg-rs - Background Removal Tool");
    println!("Input: {:?}", args.input);
    println!("Output: {:?}", args.output);
    println!("Model: {}", args.model);
    println!();

    let mut manager = match ModelManager::from_file(Path::new(&args.model)) {
        Ok(m) => m,
        Err(e) => {
            eprintln!("❌ Failed to load model: {}", e);
            process::exit(1);
        }
    };

    println!("✅ Model loaded\n");

    println!("📂 Loading image...");
    let img = match open(&args.input) {
        Ok(img) => img,
        Err(e) => {
            eprintln!("❌ Failed to load image: {}", e);
            process::exit(1);
        }
    };

    let options = RemovalOptionsBuilder::default()
        .threshold(args.threshold)
        .binary(args.binary)
        .sticker(args.sticker)
        .build()
        .unwrap();

    println!("🖼️  Processing image...");

    let result = match rembg(&mut manager, img, &options) {
        Ok(result) => result,
        Err(e) => {
            eprintln!("❌ Error: {}", e);
            process::exit(1);
        }
    };

    println!("💾 Saving result...");
    let result_img: DynamicImage = DynamicImage::ImageRgba8(result.image().clone());
    if !args.no_compress {
        match compress_png(&result_img) {
            Ok(bytes) => match std::fs::write(&args.output, bytes) {
                Ok(_) => {}
                Err(e) => {
                    eprintln!("❌ Writing failed: {e}");
                    process::exit(1);
                }
            },
            Err(e) => {
                eprintln!("⚠️  Compression failed ({e}); saving uncompressed PNG");
                if let Err(save_error) = result_img.save(&args.output) {
                    eprintln!("❌ Failed to save result: {save_error}");
                    process::exit(1);
                }
            }
        }
    } else if let Err(e) = result_img.save(&args.output) {
        eprintln!("❌ Failed to save result: {}", e);
        process::exit(1);
    }

    if args.save_mask {
        let mask_path = generate_mask_path(&args.output);
        println!("🎭 Saving mask to: {:?}", mask_path);

        let mask_img = result.mask();
        if let Err(e) = mask_img.save(&mask_path) {
            eprintln!("⚠️  Failed to save mask: {}", e);
        }
    }

    println!();
    println!("✅ Background removed successfully!");
    println!("Output saved to: {:?}", args.output);
    if args.save_mask {
        println!("🎭 Mask saved alongside output");
    }
}

fn run_erase_text(args: &EraseTextArgs) {
    println!("🧹 rembg-rs - Text removal");
    println!("Input: {:?}", args.input);
    println!("Output: {:?}", args.output);
    println!("Model: {}", args.model);
    println!();

    let mode = MaskMode::parse(&args.mode).unwrap_or(MaskMode::Chars);
    let quality = Quality::parse(&args.quality).unwrap_or(Quality::Full);

    let image = match open(&args.input) {
        Ok(image) => image.to_rgb8(),
        Err(error) => {
            eprintln!("❌ Failed to load image: {error}");
            process::exit(1);
        }
    };

    let hints = match &args.hints {
        Some(path) => {
            let text = match std::fs::read_to_string(path) {
                Ok(text) => text,
                Err(error) => {
                    eprintln!("❌ Failed to read the hints: {error}");
                    process::exit(1);
                }
            };
            match Hints::from_json(&text) {
                Ok(hints) => hints,
                Err(error) => {
                    eprintln!("❌ {error}");
                    process::exit(1);
                }
            }
        }
        None => Hints::default(),
    };

    // The model is needed only for the windows that are not flat.
    let mut model = match InpaintModel::from_file(Path::new(&args.model)) {
        Ok(model) => Some(model),
        Err(error) => {
            eprintln!("⚠️  The model did not load ({error}); only the flat fill will run");
            None
        }
    };

    let options = EraseOptions {
        mode,
        quality,
        second_pass: args.second_pass,
    };
    let result = match erase_text(model.as_mut(), &image, &hints, &options) {
        Ok(result) => result,
        Err(error) => {
            eprintln!("❌ Error: {error}");
            process::exit(1);
        }
    };

    let output = DynamicImage::ImageRgb8(result.image.clone());
    if let Err(error) = output.save(&args.output) {
        eprintln!("❌ Failed to save the result: {error}");
        process::exit(1);
    }
    if args.save_mask {
        let mask_path = generate_mask_path(&args.output);
        if let Err(error) = DynamicImage::ImageLuma8(result.mask.clone()).save(&mask_path) {
            eprintln!("⚠️  Failed to save the mask: {error}");
        }
    }
    println!();
    println!("✅ The text is erased.");
    println!(
        "Windows: {}, model calls: {}, {} ms",
        result.windows, result.model_calls, result.elapsed_ms
    );
    println!("Output saved to: {:?}", args.output);
}

fn generate_mask_path(output_path: &Path) -> std::path::PathBuf {
    let file_stem = output_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("output");

    let extension = output_path
        .extension()
        .and_then(|s| s.to_str())
        .unwrap_or("png");

    let parent = output_path.parent().unwrap_or(Path::new("."));

    parent.join(format!("{}_mask.{}", file_stem, extension))
}
