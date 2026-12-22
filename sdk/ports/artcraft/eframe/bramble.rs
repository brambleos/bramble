//! eframe on Bramble: windows from the desktop, pictures drawn by the processor.
//!
//! A frame runs only when there is input, when egui asked for one or when its time has come;
//! between frames the thread sleeps in the kernel. See the bramble-egui crate for the drawing.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bramble_egui::{Hub, Keys, Next, View, bramble_gui::Event as DeskEvent, dialog, wake};
use egui::{Color32, RawInput, ViewportCommand, ViewportId};

use super::{epi_integration, viewport_hooks, winit_integration};
use crate::epi::{self, App, AppCreator, CreationContext, NativeOptions};

/// The least time between two frames when the first showed nothing: a program that always asks
/// for the next frame then takes 60 a second, not as many as it can.
const PACE: Duration = Duration::from_millis(16);

/// A program that reads its keys itself, and all of a frame's, says so under this name.
const TAKES_ALL_KEYS: &str = "bramble_takes_all_keys";

const SIZE_KEY: &str = "bramble_window_size";

/// What each frame cost, for measuring: written to ~/.bramble-egui-stats when that file exists.
/// The desktop starts the programs, so a variable of the shell does not reach them.
struct Stats(std::fs::File);

impl Stats {
    fn open() -> Option<Stats> {
        let file = std::path::PathBuf::from(std::env::var_os("HOME")?).join(".bramble-egui-stats");
        std::fs::OpenOptions::new().append(true).open(file).ok().map(Stats)
    }

    fn line(&mut self, text: std::fmt::Arguments<'_>) {
        use std::io::Write as _;
        _ = self.0.write_all(format!("{text}\n").as_bytes());
    }
}

/// When egui wants the next frame.
#[derive(Default)]
struct Due(Mutex<Option<Instant>>);

impl Due {
    fn ask(&self, delay: Duration) {
        let Some(when) = Instant::now().checked_add(delay) else { return };
        let mut due = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if due.is_none_or(|d| when < d) {
            *due = Some(when);
            drop(due);
            if !bramble_egui::hub::on_owner() {
                wake();
            }
        }
    }

    fn get(&self) -> Option<Instant> {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = None;
    }
}

/// A program takes an empty answer of a file dialog for "this system has none" and says so, unless
/// there is a portal or zenity on the path. Our dialogs are in the program itself (bramble-egui's
/// dialog.rs), so each package brings a zenity that only cancels, in a folder of its own.
fn dialogs_are_there() {
    let folder = std::fs::read_dir("/usr/lib/artcraft").into_iter().flatten().flatten().map(|e| e.path()).find(|p| p.join("zenity").is_file());
    if let Some(folder) = folder {
        let mut path = std::env::var_os("PATH").unwrap_or_default();
        path.push(":");
        path.push(folder);
        // Before the program made a thread that could read it.
        #[allow(unsafe_code)]
        unsafe {
            std::env::set_var("PATH", path);
        }
    }
}

pub fn run(app_name: &str, options: NativeOptions, egui_ctx: Option<egui::Context>, creator: AppCreator<'_>) -> crate::Result {
    let begun = Instant::now();
    let mut stats = Stats::open();
    dialogs_are_there();
    let app_id = options.viewport.app_id.clone().unwrap_or_else(|| app_name.to_owned());
    let storage = match &options.persistence_path {
        Some(file) => epi_integration::create_storage_with_file(file),
        None => epi_integration::create_storage(&app_id),
    };
    let ctx = egui_ctx.unwrap_or_else(|| winit_integration::create_egui_context(storage.as_deref()));
    // Further windows of a program show inside its first one.
    ctx.set_embed_viewports(true);
    // As on other desktops; egui's 0.3 s is measured from frame to frame, and a frame may be slow.
    ctx.options_mut(|o| o.input_options.max_double_click_delay = 0.5);

    let hub = Hub::new();
    let due = Arc::new(Due::default());
    ctx.set_request_repaint_callback({
        let due = due.clone();
        move |info| due.ask(info.delay)
    });

    let size = options.viewport.inner_size.unwrap_or(egui::vec2(1024.0, 700.0));
    #[cfg(feature = "persistence")]
    let size = if options.persist_window {
        storage.as_deref().and_then(|s| epi::get_value::<egui::Vec2>(s, SIZE_KEY)).unwrap_or(size)
    } else {
        size
    };
    #[cfg(not(feature = "persistence"))]
    let _ = SIZE_KEY;
    let title = options.viewport.title.clone().unwrap_or_else(|| app_name.to_owned());
    let mut view = View::open(&title, size)
        .map_err(|e| crate::Error::AppCreation(format!("the desktop opened no window (error {e})").into()))?;
    view.clipboard_shortcuts = options.clipboard_shortcuts;
    // The desktop says at once how large the window is and at what scale; the first frame waits
    // for it, or it would be laid out twice.
    let limit = Instant::now() + Duration::from_millis(500);
    loop {
        match hub.next(Some(limit)) {
            Next::Event(id, e) if id == view.id() => {
                let sized = matches!(e, DeskEvent::Resize { .. });
                view.event(e, ctx.zoom_factor());
                if sized {
                    break;
                }
            }
            Next::Time => break,
            _ => {}
        }
    }

    let info = epi::IntegrationInfo { cpu_usage: None };
    let none = raw_window_handle::HandleError::NotSupported;
    let cc = CreationContext {
        egui_ctx: ctx.clone(),
        integration_info: info.clone(),
        storage: storage.as_deref(),
        #[cfg(feature = "glow")]
        gl: None,
        #[cfg(feature = "glow")]
        get_proc_address: None,
        #[cfg(feature = "wgpu_no_default_features")]
        wgpu_render_state: None,
        window: None,
        raw_window_handle: Err(none.clone()),
        raw_display_handle: Err(none.clone()),
    };
    let mut app: Box<dyn App + '_> = creator(&cc).map_err(crate::Error::AppCreation)?;
    let mut frame = epi::Frame {
        info,
        storage,
        #[cfg(feature = "glow")]
        gl: None,
        #[cfg(feature = "glow")]
        glow_register_native_texture: None,
        #[cfg(feature = "wgpu_no_default_features")]
        wgpu_surface_config: None,
        #[cfg(feature = "wgpu_no_default_features")]
        wgpu_render_state: None,
        window: None,
        raw_window_handle: Err(none.clone()),
        raw_display_handle: Err(none),
        activation_token: None,
        egui_ctx: Some(ctx.clone()),
    };
    if let Some(s) = &mut stats {
        s.line(format_args!("app made after {:?}", begun.elapsed()));
    }

    due.ask(Duration::ZERO);
    let mut pending = RawInput::default();
    let mut last_save = Instant::now();
    let mut earliest = Instant::now();
    let mut frames = 0u64;
    loop {
        // Sleep until something is to be done, then take all that has come.
        let mut until = if view.has_input() { Some(earliest) } else { due.get().map(|d| d.max(earliest)) };
        loop {
            match hub.next(until) {
                Next::Event(id, e) => {
                    if id == view.id() {
                        view.event(e, ctx.zoom_factor());
                    }
                }
                Next::Woken => {
                    if dialog::serve(&hub) {
                        // The answer is waiting for the program to read it.
                        due.ask(Duration::ZERO);
                    }
                }
                Next::Time => break,
            }
            until = if view.has_input() { Some(earliest) } else { due.get().map(|d| d.max(earliest)) };
        }

        due.clear();
        let t0 = Instant::now();
        let shown = view.shown;
        let mut raw = core::mem::take(&mut pending);
        let all = ctx.text_edit_focused() || ctx.data(|d| d.get_temp(egui::Id::new(TAKES_ALL_KEYS))).unwrap_or(false);
        raw.append(view.take_input(ctx.zoom_factor(), if all { Keys::All } else { Keys::One }));
        raw.time = Some(begun.elapsed().as_secs_f64());
        viewport_hooks::with(|hooks| hooks.raw_input_with_key_tokens(&ctx, &mut raw, &[]));
        app.raw_input_hook(&ctx, &mut raw);
        let closing = raw.viewport().close_requested();

        let commands: Vec<ViewportCommand>;
        let mut cost = None;
        if shown {
            still(&ctx);
            let mut out = ctx.run_ui(raw, |ui| {
                app.logic(ui.ctx(), &mut frame);
                app.ui(ui, &mut frame);
            });
            frame.info.cpu_usage = Some(t0.elapsed().as_secs_f32());
            commands = out.viewport_output.get_mut(&ViewportId::ROOT).map(|v| core::mem::take(&mut v.commands)).unwrap_or_default();
            let clear = app.clear_color(&ctx.global_style().visuals).map(|c| (c.clamp(0.0, 1.0) * 255.0).round() as u8);
            let [r, g, b, a] = clear;
            let ran = t0.elapsed();
            cost = Some((ran, view.show(&ctx, &mut out, Color32::from_rgba_premultiplied(r, g, b, a))));
        } else {
            // Nobody sees the window: the program goes on with its work and draws nothing.
            let mut out = ctx.run_logic(&raw, |ctx| app.logic(ctx, &mut frame));
            pending = raw;
            pending.viewports.clear();
            commands = out.viewport_commands.remove(&ViewportId::ROOT).unwrap_or_default();
        }
        frames += 1;
        if let Some(s) = &mut stats
            && let Some((ran, c)) = cost
        {
            s.line(format_args!(
                "frame {frames} at {:.3} ui {:.2} load {:.2} ({} px) compare {:.2} mesh {:.2} draw {:.2} show {:.2} ms, {} pixels {} draws",
                begun.elapsed().as_secs_f64(), ran.as_secs_f64() * 1e3, c.load.as_secs_f64() * 1e3, c.loaded, c.compare.as_secs_f64() * 1e3, c.mesh.as_secs_f64() * 1e3,
                c.draw.as_secs_f64() * 1e3, c.show.as_secs_f64() * 1e3, c.pixels, c.draws
            ));
        }

        let kept_open = commands.contains(&ViewportCommand::CancelClose);
        view.commands(&commands, ctx.zoom_factor());
        if closing && !kept_open {
            break;
        }
        // Showing a picture waits for the screen. A frame without one sets its own pace.
        let drew = cost.is_some_and(|(_, c)| c.pixels > 0);
        earliest = if drew { Instant::now() } else { t0 + PACE };
        if last_save.elapsed() > app.auto_save_interval() {
            save(&mut *app, &mut frame, &ctx, &view, options.persist_window);
            last_save = Instant::now();
        }
    }
    save(&mut *app, &mut frame, &ctx, &view, options.persist_window);
    ctx.on_exit();
    #[cfg(feature = "glow")]
    app.on_exit(None);
    #[cfg(not(feature = "glow"))]
    app.on_exit();
    Ok(())
}

/// Turns moving pictures off: a blinking caret alone draws two frames a second for as long as a
/// field has the focus, which took 11 to 18 % of a core while nothing happened. Programs set their
/// style again with their theme, so this looks before every frame.
fn still(ctx: &egui::Context) {
    let style = ctx.global_style();
    if style.animation_time > 0.0 || style.visuals.text_cursor.blink {
        ctx.all_styles_mut(|s| {
            s.animation_time = 0.0;
            s.visuals.text_cursor.blink = false;
        });
    }
}

fn save(app: &mut dyn App, frame: &mut epi::Frame, ctx: &egui::Context, view: &View, window: bool) {
    let Some(storage) = frame.storage.as_deref_mut() else { return };
    #[cfg(feature = "persistence")]
    {
        if window {
            let (w, h) = view.window.size();
            epi::set_value(storage, SIZE_KEY, &(egui::vec2(w as f32, h as f32) / view.scale));
        }
        if app.persist_egui_memory() {
            ctx.memory(|m| epi::set_value(storage, "egui", m));
        }
    }
    #[cfg(not(feature = "persistence"))]
    let _ = (ctx, view, window);
    app.save(storage);
    storage.flush();
}
