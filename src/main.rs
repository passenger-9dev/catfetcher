mod app;
mod cards;
mod design;
mod engine;
mod extras;
mod features;
mod grab;
mod icon;
mod insights;
mod listview;
mod model;
mod palette;
mod sidebar;
mod torrent;
mod torrentui;
mod ui;
mod vault;
mod windows;

use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::sync::Arc;

impl eframe::App for app::App {
    fn logic(&mut self, ctx: &egui::Context, _frame: &mut eframe::Frame) {
        if !self.fonts_ready {
            self.fonts_ready = true;
            ui::setup_fonts(ctx);
            self.logo = Some(ctx.load_texture("catfetcher-logo", icon::color_image(96), egui::TextureOptions::LINEAR));
        }
        // Follows Light / Dark / System, and the computer's own switch when set to System.
        self.refresh_style(ctx);
        self.tick(ctx);
        self.expire_undo();
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
        let ctx = ui.ctx().clone();
        if let Some(path) = self.screenshot.clone() {
            self.frames += 1;
            ctx.request_repaint();
            if self.frames >= 120 && !self.shot_requested {
                self.shot_requested = true;
                let done = self.shot_done.clone();
                ctx.request_screenshot(move |img: Arc<egui::ColorImage>| {
                    if let Err(e) = save_png(&path, &img) {
                        eprintln!("could not save screenshot: {}", e);
                    }
                    done.store(true, Ordering::SeqCst);
                });
            }
            if self.shot_done.load(Ordering::SeqCst) {
                ctx.send_viewport_cmd(egui::ViewportCommand::Close);
            }
            // Safety net: never hang if the picture never arrives.
            if self.frames > 1200 {
                std::process::exit(1);
            }
        }
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        if self.screenshot.is_none() {
            self.shutdown();
        }
    }
}

fn save_png(path: &PathBuf, img: &egui::ColorImage) -> Result<(), String> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
    }
    let [w, h] = img.size;
    let mut data = Vec::with_capacity(w * h * 4);
    for c in &img.pixels {
        data.extend_from_slice(&c.to_srgba_unmultiplied());
    }
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut enc = png::Encoder::new(std::io::BufWriter::new(file), w as u32, h as u32);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().map_err(|e| e.to_string())?;
    writer.write_image_data(&data).map_err(|e| e.to_string())?;
    Ok(())
}

fn main() -> eframe::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    let mut screenshot: Option<PathBuf> = None;
    let mut i = 1;
    while i < args.len() {
        if args[i] == "--screenshot" && i + 1 < args.len() {
            screenshot = Some(PathBuf::from(&args[i + 1]));
            i += 1;
        } else if let Some(v) = args[i].strip_prefix("--screenshot=") {
            screenshot = Some(PathBuf::from(v));
        }
        i += 1;
    }
    // `--write-icon <file.png>` saves the app icon as a 1024-pixel picture and exits.
    if let Some(pos) = args.iter().position(|a| a == "--write-icon") {
        let out = PathBuf::from(args.get(pos + 1).cloned().unwrap_or_else(|| "catfetcher-icon.png".into()));
        if let Err(e) = save_png(&out, &icon::color_image(1024)) {
            eprintln!("could not save the icon: {}", e);
            std::process::exit(1);
        }
        return Ok(());
    }
    let shot = screenshot.is_some();

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("CatFetcher")
        .with_app_id("catfetcher")
        .with_icon(Arc::new(icon::icon_data(256)))
        .with_inner_size([814.0, 481.0])
        .with_min_inner_size([560.0, 320.0])
        .with_fullsize_content_view(true)
        .with_title_shown(false);
    if shot {
        viewport = viewport.with_active(false);
        #[cfg(target_os = "windows")]
        {
            viewport = viewport.with_window_level(egui::WindowLevel::AlwaysOnBottom);
        }
    }
    #[allow(unused_mut)]
    let mut options = eframe::NativeOptions { viewport, ..Default::default() };
    #[cfg(target_os = "macos")]
    if shot {
        options.event_loop_builder = Some(Box::new(|builder| {
            use winit::platform::macos::EventLoopBuilderExtMacOS;
            builder.with_activate_ignoring_other_apps(false);
        }));
    }
    eframe::run_native("CatFetcher", options, Box::new(move |_cc| Ok(Box::new(app::App::new(screenshot)))))
}
