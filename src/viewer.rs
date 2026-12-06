use std::{
    collections::{HashMap, HashSet, VecDeque},
    fs,
    io::BufReader,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc,
        mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError},
    },
    thread,
    time::Duration,
};

use eframe::egui::{
    self, Align2, Color32, ColorImage, Event, FontId, Key, Mesh, MouseWheelUnit, PointerButton,
    Pos2, Rect, RichText, Sense, Shape, Stroke, TextureHandle, TextureOptions, Vec2,
    ViewportCommand, pos2, vec2,
};
use eframe::emath::GuiRounding;
use eframe::epaint::Vertex;
use image::{
    AnimationDecoder, ColorType, DynamicImage, ImageFormat, ImageReader,
    codecs::{gif::GifDecoder, webp::WebPDecoder},
};
use serde::{Deserialize, Serialize};

use crate::platform;
use sha2::{Digest, Sha256};

const APP_NAME: &str = "Spectral Viewer";
const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const LATEST_RELEASE_URL: &str =
    "https://api.github.com/repos/lummasharp/Spectral-Viewer/releases/latest";
const MIN_ZOOM: f32 = 0.02;
const MAX_ZOOM: f32 = 64.0;
const FIT_PADDING: f32 = 48.0;
const CHECKER_SIZE: f32 = 12.0;
const STORAGE_KEY: &str = "spectral-viewer-preferences";
const CACHE_MAX_BYTES: usize = 256 * 1024 * 1024;
const CACHE_MAX_IMAGES: usize = 16;
const KEY_ZOOM_STEP: f32 = 1.25;
const TOOLBAR_WIDTH: f32 = 514.0;
const TOOLBAR_MARGIN: f32 = 12.0;
// Browsers treat GIF delays under 20 ms as 100 ms; match them so old GIFs don't race.
const MIN_FRAME_DELAY: Duration = Duration::from_millis(20);
const DEFAULT_FRAME_DELAY: Duration = Duration::from_millis(100);
const IMAGE_EXTENSIONS: &[&str] = &[
    "avif", "bmp", "dds", "exr", "gif", "hdr", "ico", "jpeg", "jpg", "pbm", "pgm", "png", "pnm",
    "ppm", "qoi", "svg", "tga", "tif", "tiff", "webp",
];

#[derive(Clone, Copy, Default)]
struct ViewTransform {
    quarter_turns: u8,
    flip_horizontal: bool,
    flip_vertical: bool,
}

#[derive(Default, Deserialize, Serialize)]
#[serde(default)]
struct Preferences {
    fullscreen: bool,
    nearest_neighbor: bool,
    ignored_update: Option<String>,
}

#[derive(Deserialize)]
struct GithubRelease {
    tag_name: String,
    #[serde(default)]
    html_url: String,
    assets: Vec<GithubAsset>,
}

#[derive(Deserialize)]
struct GithubAsset {
    name: String,
    browser_download_url: String,
    digest: Option<String>,
}

#[derive(Clone)]
struct AvailableUpdate {
    tag: String,
    version: String,
    page_url: String,
    /// Present only where the app can install its own updates (Windows).
    installer: Option<UpdateInstaller>,
}

#[derive(Clone)]
struct UpdateInstaller {
    download_url: String,
    sha256: String,
}

enum UpdateInstallState {
    Idle,
    Downloading,
    Failed(String),
}

struct Frame {
    image: Arc<ColorImage>,
    delay: Duration,
}

type Frames = Arc<[Frame]>;

struct DecodedImage {
    frames: Frames,
    size: Vec2,
    bytes: usize,
    metadata: ImageMetadata,
}

#[derive(Clone)]
struct ImageMetadata {
    width: usize,
    height: usize,
    format: String,
    color_mode: String,
    file_size: u64,
}

struct DecodeResult {
    path: PathBuf,
    result: Result<DecodedImage, String>,
}

struct ImageDecoder {
    foreground: Sender<PathBuf>,
    preload: Sender<PathBuf>,
    results: Receiver<DecodeResult>,
}

impl ImageDecoder {
    fn new(ctx: egui::Context) -> Self {
        let (foreground_tx, foreground_rx) = mpsc::channel();
        let (preload_tx, preload_rx) = mpsc::channel();
        let (result_tx, result_rx) = mpsc::channel();
        thread::Builder::new()
            .name("spectral-image-decoder".to_owned())
            .spawn(move || decoder_worker(ctx, foreground_rx, preload_rx, result_tx))
            .expect("failed to start image decoder");
        Self {
            foreground: foreground_tx,
            preload: preload_tx,
            results: result_rx,
        }
    }
}

#[derive(Default)]
struct ImageCache {
    images: HashMap<PathBuf, DecodedImage>,
    recently_used: VecDeque<PathBuf>,
    bytes: usize,
}

impl ImageCache {
    fn get(&mut self, path: &Path) -> Option<Frames> {
        let frames = self.images.get(path)?.frames.clone();
        self.touch(path);
        Some(frames)
    }

    fn remove(&mut self, path: &Path) {
        if let Some(removed) = self.images.remove(path) {
            self.bytes -= removed.bytes;
        }
        self.recently_used.retain(|item| item != path);
    }

    fn insert(&mut self, path: PathBuf, image: DecodedImage) {
        if image.bytes > CACHE_MAX_BYTES {
            return;
        }
        if let Some(previous) = self.images.remove(&path) {
            self.bytes -= previous.bytes;
        }
        self.bytes += image.bytes;
        self.images.insert(path.clone(), image);
        self.touch(&path);

        while self.bytes > CACHE_MAX_BYTES || self.images.len() > CACHE_MAX_IMAGES {
            let Some(oldest) = self.recently_used.pop_front() else {
                break;
            };
            if let Some(removed) = self.images.remove(&oldest) {
                self.bytes -= removed.bytes;
            }
        }
    }

    fn size(&self, path: &Path) -> Option<Vec2> {
        self.images.get(path).map(|image| image.size)
    }

    fn metadata(&self, path: &Path) -> Option<ImageMetadata> {
        self.images.get(path).map(|image| image.metadata.clone())
    }

    fn touch(&mut self, path: &Path) {
        self.recently_used.retain(|item| item != path);
        self.recently_used.push_back(path.to_owned());
    }
}

pub struct ViewerApp {
    texture: Option<TextureHandle>,
    frames: Frames,
    frame_index: usize,
    next_frame_time: f64,
    image_size: Vec2,
    current_path: Option<PathBuf>,
    folder_images: Vec<PathBuf>,
    current_index: Option<usize>,
    zoom: f32,
    pan: Vec2,
    fit_requested: bool,
    error: Option<String>,
    transform: ViewTransform,
    preferences: Preferences,
    decoder: ImageDecoder,
    cache: ImageCache,
    pending_preloads: HashSet<PathBuf>,
    loading: bool,
    image_metadata: Option<ImageMetadata>,
    update_results: Receiver<Option<AvailableUpdate>>,
    available_update: Option<AvailableUpdate>,
    update_install_results: Receiver<Result<(), String>>,
    update_install_sender: Sender<Result<(), String>>,
    update_install_state: UpdateInstallState,
    pending_delete: Option<PathBuf>,
    delete_error: Option<String>,
}

impl ViewerApp {
    pub fn new(cc: &eframe::CreationContext<'_>, initial_path: Option<PathBuf>) -> Self {
        cc.egui_ctx.set_visuals(egui::Visuals::dark());
        // Ctrl +/- zoom the image, not the whole UI.
        cc.egui_ctx
            .options_mut(|options| options.zoom_with_keyboard = false);
        let preferences: Preferences = cc
            .storage
            .and_then(|storage| eframe::get_value(storage, STORAGE_KEY))
            .unwrap_or_default();
        if preferences.fullscreen {
            cc.egui_ctx
                .send_viewport_cmd(ViewportCommand::Fullscreen(true));
        }
        cc.egui_ctx
            .send_viewport_cmd(ViewportCommand::Visible(true));
        let update_results =
            start_update_check(cc.egui_ctx.clone(), preferences.ignored_update.clone());
        let (update_install_sender, update_install_results) = mpsc::channel();
        let mut app = Self {
            texture: None,
            frames: Frames::from([]),
            frame_index: 0,
            next_frame_time: 0.0,
            image_size: Vec2::ZERO,
            current_path: None,
            folder_images: Vec::new(),
            current_index: None,
            zoom: 1.0,
            pan: Vec2::ZERO,
            fit_requested: true,
            error: None,
            transform: ViewTransform::default(),
            preferences,
            decoder: ImageDecoder::new(cc.egui_ctx.clone()),
            cache: ImageCache::default(),
            pending_preloads: HashSet::new(),
            loading: false,
            image_metadata: None,
            update_results,
            available_update: None,
            update_install_results,
            update_install_sender,
            update_install_state: UpdateInstallState::Idle,
            pending_delete: None,
            delete_error: None,
        };

        if let Some(path) = initial_path {
            app.open_path(&cc.egui_ctx, path);
        }
        app
    }

    fn open_dialog(&mut self, ctx: &egui::Context) {
        let mut dialog = rfd::FileDialog::new().add_filter("Images", IMAGE_EXTENSIONS);
        if let Some(parent) = self.current_path.as_deref().and_then(Path::parent) {
            dialog = dialog.set_directory(parent);
        }
        if let Some(path) = dialog.pick_file() {
            self.open_path(ctx, path);
        }
    }

    fn open_path(&mut self, ctx: &egui::Context, path: PathBuf) {
        let path = path.canonicalize().unwrap_or(path);
        self.current_path = Some(path.clone());
        self.folder_images = images_in_same_folder(&path);
        self.current_index = self.folder_images.iter().position(|item| item == &path);
        self.texture = None;
        self.frames = Frames::from([]);
        self.image_size = Vec2::ZERO;
        self.image_metadata = None;
        self.zoom = 1.0;
        self.pan = Vec2::ZERO;
        self.fit_requested = true;
        self.error = None;
        self.transform = ViewTransform::default();
        self.loading = true;
        ctx.send_viewport_cmd(ViewportCommand::Title(self.window_title()));

        if let Some(frames) = self.cache.get(&path) {
            self.install_image(ctx, &path, frames);
        } else if self.decoder.foreground.send(path).is_err() {
            self.loading = false;
            self.error = Some("The image decoder stopped unexpectedly".to_owned());
        }
        self.preload_adjacent();
    }

    fn install_image(&mut self, ctx: &egui::Context, path: &Path, frames: Frames) {
        let Some(first) = frames.first() else {
            return;
        };
        self.image_size = self
            .cache
            .size(path)
            .unwrap_or_else(|| vec2(first.image.width() as f32, first.image.height() as f32));
        self.image_metadata = self.cache.metadata(path);
        self.texture = Some(ctx.load_texture(
            path.to_string_lossy(),
            first.image.clone(),
            self.texture_options(),
        ));
        self.frame_index = 0;
        self.next_frame_time = ctx.input(|input| input.time) + first.delay.as_secs_f64();
        self.frames = frames;
        self.loading = false;
        self.error = None;
    }

    fn texture_options(&self) -> TextureOptions {
        if self.preferences.nearest_neighbor {
            TextureOptions::NEAREST
        } else {
            TextureOptions::LINEAR
        }
    }

    fn advance_animation(&mut self, ctx: &egui::Context) {
        if self.frames.len() < 2 {
            return;
        }
        let now = ctx.input(|input| input.time);
        if now >= self.next_frame_time {
            self.frame_index = (self.frame_index + 1) % self.frames.len();
            let frame = &self.frames[self.frame_index];
            let options = self.texture_options();
            if let Some(texture) = &mut self.texture {
                texture.set(frame.image.clone(), options);
            }
            self.next_frame_time += frame.delay.as_secs_f64();
            // After a stall (minimized window, slow decode) resync instead of fast-forwarding.
            if self.next_frame_time < now {
                self.next_frame_time = now + frame.delay.as_secs_f64();
            }
        }
        ctx.request_repaint_after(Duration::from_secs_f64(
            (self.next_frame_time - now).max(0.0),
        ));
    }

    fn current_frame(&self) -> Option<&Frame> {
        self.frames.get(self.frame_index)
    }

    fn clear_image(&mut self, ctx: &egui::Context) {
        self.current_path = None;
        self.folder_images.clear();
        self.current_index = None;
        self.texture = None;
        self.frames = Frames::from([]);
        self.image_metadata = None;
        self.loading = false;
        self.error = None;
        ctx.send_viewport_cmd(ViewportCommand::Title(self.window_title()));
    }

    fn copy_to_clipboard(&self, ctx: &egui::Context) {
        if let Some(frame) = self.current_frame() {
            ctx.copy_image((*frame.image).clone());
        }
    }

    fn show_in_folder(&self) {
        if let Some(path) = &self.current_path {
            platform::show_in_file_manager(path);
        }
    }

    fn delete_current(&mut self) {
        if self.current_path.is_some() {
            self.pending_delete = self.current_path.clone();
        }
    }

    fn confirm_delete(&mut self, ctx: &egui::Context, path: PathBuf) {
        if let Err(error) = trash::delete(&path) {
            self.delete_error = Some(format!(
                "Could not move \"{}\" to the {}: {error}",
                display_name(&path),
                platform::TRASH_NAME
            ));
            return;
        }

        self.cache.remove(&path);
        let index = self.current_index.unwrap_or(0);
        self.folder_images.retain(|item| item != &path);
        let next = self
            .folder_images
            .get(index.min(self.folder_images.len().saturating_sub(1)))
            .cloned();
        match next {
            Some(next) => self.open_path(ctx, next),
            None => self.clear_image(ctx),
        }
    }

    /// In-app confirmation instead of a native message box: on Linux those need zenity or
    /// kdialog, and this way the prompt looks the same everywhere.
    fn delete_prompt(&mut self, ctx: &egui::Context) {
        if let Some(path) = self.pending_delete.clone() {
            let mut confirmed = ctx.input(|input| input.key_pressed(Key::Enter));
            let mut cancelled = ctx.input(|input| input.key_pressed(Key::Escape));
            egui::Window::new("Delete image")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.label(format!(
                        "Move \"{}\" to the {}?",
                        display_name(&path),
                        platform::TRASH_NAME
                    ));
                    ui.add_space(8.0);
                    ui.horizontal(|ui| {
                        confirmed |= ui
                            .button(format!("Move to {}", platform::TRASH_NAME))
                            .clicked();
                        cancelled |= ui.button("Cancel").clicked();
                    });
                });
            if confirmed {
                self.pending_delete = None;
                self.confirm_delete(ctx, path);
            } else if cancelled {
                self.pending_delete = None;
            }
        } else if let Some(error) = self.delete_error.clone() {
            let mut dismissed =
                ctx.input(|input| input.key_pressed(Key::Enter) || input.key_pressed(Key::Escape));
            egui::Window::new("Delete image")
                .collapsible(false)
                .resizable(false)
                .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
                .show(ctx, |ui| {
                    ui.colored_label(Color32::from_rgb(205, 125, 125), error);
                    ui.add_space(8.0);
                    dismissed |= ui.button("OK").clicked();
                });
            if dismissed {
                self.delete_error = None;
            }
        }
    }

    fn poll_decoder(&mut self, ctx: &egui::Context) {
        while let Ok(decoded) = self.decoder.results.try_recv() {
            self.pending_preloads.remove(&decoded.path);
            match decoded.result {
                Ok(image) => {
                    let frames = image.frames.clone();
                    self.cache.insert(decoded.path.clone(), image);
                    if self.current_path.as_deref() == Some(decoded.path.as_path()) {
                        self.install_image(ctx, &decoded.path, frames);
                    }
                }
                Err(error) if self.current_path.as_deref() == Some(decoded.path.as_path()) => {
                    self.loading = false;
                    self.error = Some(format!(
                        "Could not open {}: {error}",
                        decoded.path.display()
                    ));
                }
                Err(_) => {}
            }
        }
    }

    fn poll_update_check(&mut self) {
        if let Ok(update) = self.update_results.try_recv() {
            self.available_update = update;
        }
    }

    fn poll_update_install(&mut self, ctx: &egui::Context) {
        if let Ok(result) = self.update_install_results.try_recv() {
            match result {
                Ok(()) => ctx.send_viewport_cmd(ViewportCommand::Close),
                Err(error) => self.update_install_state = UpdateInstallState::Failed(error),
            }
        }
    }

    fn install_update(&mut self, ctx: &egui::Context, update: AvailableUpdate) {
        self.update_install_state = UpdateInstallState::Downloading;
        let sender = self.update_install_sender.clone();
        let ctx = ctx.clone();
        thread::Builder::new()
            .name("spectral-update-installer".to_owned())
            .spawn(move || {
                let result = download_and_launch_update(&update);
                let _ = sender.send(result);
                ctx.request_repaint();
            })
            .expect("failed to start update installer");
    }

    fn preload_adjacent(&mut self) {
        let Some(current) = self.current_index else {
            return;
        };
        let len = self.folder_images.len();
        if len < 2 {
            return;
        }
        for direction in [-1, 1] {
            let path = self.folder_images[wrapped_index(current, direction, len)].clone();
            if !self.cache.images.contains_key(&path)
                && self.pending_preloads.insert(path.clone())
                && self.decoder.preload.send(path.clone()).is_err()
            {
                self.pending_preloads.remove(&path);
            }
        }
    }

    fn navigate(&mut self, ctx: &egui::Context, direction: isize) {
        if self.folder_images.is_empty() {
            return;
        }
        let next = wrapped_index(
            self.current_index.unwrap_or(0),
            direction,
            self.folder_images.len(),
        );
        self.open_path(ctx, self.folder_images[next].clone());
    }

    fn window_title(&self) -> String {
        self.current_path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| format!("{} - {APP_NAME}", name.to_string_lossy()))
            .unwrap_or_else(|| APP_NAME.to_owned())
    }

    fn fit_to(&mut self, available: Vec2) {
        if self.image_size.x <= 0.0 || self.image_size.y <= 0.0 {
            return;
        }
        self.zoom = fit_zoom(self.display_image_size(), available, FIT_PADDING);
        self.pan = Vec2::ZERO;
        self.fit_requested = false;
    }

    fn display_image_size(&self) -> Vec2 {
        transformed_size(self.image_size, self.transform.quarter_turns)
    }

    fn rotate_clockwise(&mut self) {
        self.transform.quarter_turns = (self.transform.quarter_turns + 1) % 4;
    }

    fn rotate_counterclockwise(&mut self) {
        self.transform.quarter_turns = (self.transform.quarter_turns + 3) % 4;
    }

    fn toggle_fullscreen(&mut self, ctx: &egui::Context) {
        self.preferences.fullscreen = !self.preferences.fullscreen;
        ctx.send_viewport_cmd(ViewportCommand::Fullscreen(self.preferences.fullscreen));
    }

    fn toggle_scaling(&mut self, ctx: &egui::Context) {
        self.preferences.nearest_neighbor = !self.preferences.nearest_neighbor;
        let options = self.texture_options();
        if let Some(frame) = self.frames.get(self.frame_index)
            && let Some(texture) = &mut self.texture
        {
            texture.set(frame.image.clone(), options);
        }
        ctx.request_repaint();
    }

    fn zoom_by(&mut self, factor: f32, focus: Pos2, canvas: Rect) {
        let old_zoom = self.zoom;
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan = (focus - canvas.center())
            - ((focus - canvas.center()) - self.pan) * (self.zoom / old_zoom);
        self.fit_requested = false;
    }

    /// Keyboard zoom keeps the point at the window centre fixed.
    fn zoom_centered(&mut self, factor: f32) {
        let old_zoom = self.zoom;
        self.zoom = (self.zoom * factor).clamp(MIN_ZOOM, MAX_ZOOM);
        self.pan *= self.zoom / old_zoom;
        self.fit_requested = false;
    }

    fn handle_shortcuts(&mut self, ctx: &egui::Context) {
        // The delete prompt owns the keyboard (Enter / Escape) while it is open.
        if self.pending_delete.is_some() || self.delete_error.is_some() {
            return;
        }
        if ctx.input(|input| input.key_pressed(Key::O) && input.modifiers.command) {
            self.open_dialog(ctx);
        }
        if ctx.input(|input| {
            input.key_pressed(Key::ArrowRight)
                || input.key_pressed(Key::PageDown)
                || input.pointer.button_pressed(PointerButton::Extra2)
        }) {
            self.navigate(ctx, 1);
        }
        if ctx.input(|input| {
            input.key_pressed(Key::ArrowLeft)
                || input.key_pressed(Key::PageUp)
                || input.pointer.button_pressed(PointerButton::Extra1)
        }) {
            self.navigate(ctx, -1);
        }
        if ctx.input(|input| input.key_pressed(Key::Plus) || input.key_pressed(Key::Equals)) {
            self.zoom_centered(KEY_ZOOM_STEP);
        }
        if ctx.input(|input| input.key_pressed(Key::Minus)) {
            self.zoom_centered(1.0 / KEY_ZOOM_STEP);
        }
        // egui turns Ctrl+C into Event::Copy before it reaches key events.
        if ctx.input(|input| {
            input
                .events
                .iter()
                .any(|event| matches!(event, Event::Copy))
                || (input.key_pressed(Key::C) && input.modifiers.command)
        }) {
            self.copy_to_clipboard(ctx);
        }
        if ctx.input(|input| input.key_pressed(Key::E)) {
            self.show_in_folder();
        }
        if ctx.input(|input| input.key_pressed(Key::Delete)) {
            self.delete_current();
        }
        if ctx.input(|input| input.key_pressed(Key::Home)) && !self.folder_images.is_empty() {
            self.open_path(ctx, self.folder_images[0].clone());
        }
        if ctx.input(|input| input.key_pressed(Key::End)) && !self.folder_images.is_empty() {
            self.open_path(
                ctx,
                self.folder_images[self.folder_images.len() - 1].clone(),
            );
        }
        if ctx.input(|input| input.key_pressed(Key::F)) {
            self.fit_requested = true;
        }
        if ctx.input(|input| input.key_pressed(Key::F11)) {
            self.toggle_fullscreen(ctx);
        }
        if ctx.input(|input| input.key_pressed(Key::Escape)) && self.preferences.fullscreen {
            self.toggle_fullscreen(ctx);
        }
        if let Some(shift) =
            ctx.input(|input| input.key_pressed(Key::R).then_some(input.modifiers.shift))
        {
            if shift {
                self.rotate_counterclockwise();
            } else {
                self.rotate_clockwise();
            }
        }
        if ctx.input(|input| input.key_pressed(Key::H)) {
            self.transform.flip_horizontal = !self.transform.flip_horizontal;
        }
        if ctx.input(|input| input.key_pressed(Key::V)) {
            self.transform.flip_vertical = !self.transform.flip_vertical;
        }
        if ctx.input(|input| input.key_pressed(Key::S)) {
            self.toggle_scaling(ctx);
        }
        if ctx.input(|input| input.key_pressed(Key::Num0) && input.modifiers.command) {
            self.zoom = 1.0;
            self.pan = Vec2::ZERO;
            self.fit_requested = false;
        }

        let dropped = ctx.input(|input| {
            input
                .raw
                .dropped_files
                .iter()
                .find_map(|file| file.path.clone())
        });
        if let Some(path) = dropped {
            self.open_path(ctx, path);
        }
    }

    fn image_panel(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, canvas: Rect) {
        let response = ui.allocate_rect(canvas, Sense::click_and_drag());
        let painter = ui.painter().with_clip_rect(canvas);
        painter.rect_filled(canvas, 0.0, Color32::from_rgb(17, 18, 20));

        if self.fit_requested {
            self.fit_to(canvas.size());
        }

        if response.dragged() {
            self.pan += response.drag_delta();
            self.fit_requested = false;
            ctx.request_repaint();
        }
        if response.hovered() {
            let zoom_factor = ctx.input(|input| wheel_zoom_factor(&input.events));
            if zoom_factor != 1.0 {
                let pointer = ctx
                    .input(|input| input.pointer.hover_pos())
                    .unwrap_or(canvas.center());
                self.zoom_by(zoom_factor, pointer, canvas);
                ctx.request_repaint();
            }
        }

        if let Some(texture) = &self.texture {
            let display_size = self.display_image_size() * self.zoom;
            let image_min = canvas.center() + self.pan - display_size * 0.5;
            let image_min = if self.zoom >= 1.0 {
                image_min.round_to_pixels(painter.pixels_per_point())
            } else {
                image_min
            };
            let image_rect = Rect::from_min_size(image_min, display_size);
            let toggle_fullscreen = response.double_clicked()
                && ctx
                    .input(|input| input.pointer.interact_pos())
                    .is_some_and(|position| image_rect.contains(position));
            paint_checkerboard(&painter, image_rect, canvas);
            paint_transformed_image(&painter, texture, image_rect, self.transform);
            if toggle_fullscreen {
                self.toggle_fullscreen(ctx);
            }
        } else if self.loading {
            painter.text(
                canvas.center(),
                Align2::CENTER_CENTER,
                "Loading...",
                FontId::proportional(15.0),
                Color32::from_gray(130),
            );
        } else if self.error.is_some() {
            painter.text(
                canvas.center(),
                Align2::CENTER_CENTER,
                "Couldn't load image\nPress Ctrl+O to open another file",
                FontId::proportional(17.0),
                Color32::from_rgb(205, 125, 125),
            );
        } else {
            painter.text(
                canvas.center(),
                Align2::CENTER_CENTER,
                "Drop an image here\nor press Ctrl+O",
                FontId::proportional(17.0),
                Color32::from_gray(130),
            );
        }
    }

    fn overlay_controls(&mut self, ctx: &egui::Context, ui: &mut egui::Ui, canvas: Rect) {
        let painter = ui.painter();
        let title = self
            .current_path
            .as_deref()
            .and_then(Path::file_name)
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| APP_NAME.to_owned());
        painter.text(
            canvas.left_top() + vec2(18.0, 16.0),
            Align2::LEFT_TOP,
            title,
            FontId::proportional(15.0),
            Color32::from_gray(220),
        );

        let status = self.current_index.map_or_else(
            || format!("{:.0}%", self.zoom * 100.0),
            |index| {
                format!(
                    "{} / {}    {:.0}%",
                    index + 1,
                    self.folder_images.len(),
                    self.zoom * 100.0
                )
            },
        );
        painter.text(
            canvas.right_top() + vec2(-18.0, 16.0),
            Align2::RIGHT_TOP,
            status,
            FontId::monospace(13.0),
            Color32::from_gray(165),
        );

        if let Some(metadata) = &self.image_metadata {
            let details = format!(
                "{} x {}\n{}\n{}\n{}",
                metadata.width,
                metadata.height,
                metadata.format,
                metadata.color_mode,
                format_file_size(metadata.file_size)
            );
            let bottom_margin = if canvas.width() < 720.0 { 72.0 } else { 18.0 };
            painter.text(
                canvas.left_bottom() + vec2(18.0, -bottom_margin),
                Align2::LEFT_BOTTOM,
                details,
                FontId::monospace(12.0),
                Color32::from_gray(150),
            );
        }

        // Shrink the bar to fit narrow windows instead of letting buttons fall off the edges.
        let scale = toolbar_scale(canvas.width());
        let bar_size = vec2(TOOLBAR_WIDTH * scale, 42.0);
        let bar = Rect::from_center_size(canvas.center_bottom() - vec2(0.0, 28.0), bar_size);
        painter.rect_filled(bar, 10.0, Color32::from_black_alpha(175));

        let scaling_label = if self.preferences.nearest_neighbor {
            "Nearest"
        } else {
            "Smooth"
        };
        let labels = [
            "Open",
            "<",
            "Fit",
            "1:1",
            "Rotate",
            "Flip H",
            "Flip V",
            scaling_label,
            ">",
        ];
        let widths = [54.0, 32.0, 42.0, 42.0, 56.0, 54.0, 54.0, 72.0, 32.0];
        let mut x = bar.left() + 10.0 * scale;
        for (index, (label, width)) in labels.into_iter().zip(widths).enumerate() {
            let width = width * scale;
            let rect = Rect::from_min_size(pos2(x, bar.top() + 6.0), vec2(width, 30.0));
            let enabled = !matches!(index, 1 | 8) || !self.folder_images.is_empty();
            let response = ui.put(
                rect,
                egui::Button::new(RichText::new(label).size(14.0 * scale))
                    .fill(Color32::TRANSPARENT)
                    .stroke(Stroke::NONE)
                    .sense(if enabled {
                        Sense::click()
                    } else {
                        Sense::hover()
                    }),
            );
            if enabled && response.clicked() {
                match index {
                    0 => self.open_dialog(ctx),
                    1 => self.navigate(ctx, -1),
                    2 => self.fit_requested = true,
                    3 => {
                        self.zoom = 1.0;
                        self.pan = Vec2::ZERO;
                        self.fit_requested = false;
                    }
                    4 => self.rotate_clockwise(),
                    5 => self.transform.flip_horizontal = !self.transform.flip_horizontal,
                    6 => self.transform.flip_vertical = !self.transform.flip_vertical,
                    7 => self.toggle_scaling(ctx),
                    8 => self.navigate(ctx, 1),
                    _ => {}
                }
            }
            x += width + 2.0 * scale;
        }
    }

    fn update_prompt(&mut self, ctx: &egui::Context) {
        let Some(update) = self.available_update.clone() else {
            return;
        };

        egui::Window::new("Update available")
            .collapsible(false)
            .resizable(false)
            .anchor(Align2::CENTER_CENTER, Vec2::ZERO)
            .show(ctx, |ui| {
                ui.label(format!(
                    "Spectral Viewer {} is available. You are using {}.",
                    update.version, CURRENT_VERSION
                ));
                ui.add_space(8.0);
                match &self.update_install_state {
                    UpdateInstallState::Idle => {
                        ui.horizontal(|ui| {
                            if update.installer.is_some() {
                                if ui.button("Download now").clicked() {
                                    self.install_update(ctx, update.clone());
                                }
                            } else if ui.button("View release").clicked() {
                                ctx.open_url(egui::OpenUrl::new_tab(&update.page_url));
                                self.available_update = None;
                            }
                            if ui.button("Remind later").clicked() {
                                self.available_update = None;
                            }
                            if ui.button("Ignore this version").clicked() {
                                self.preferences.ignored_update = Some(update.tag);
                                self.available_update = None;
                            }
                        });
                    }
                    UpdateInstallState::Downloading => {
                        ui.horizontal(|ui| {
                            ui.spinner();
                            ui.label("Downloading and installing update...");
                        });
                    }
                    UpdateInstallState::Failed(error) => {
                        ui.colored_label(Color32::from_rgb(205, 125, 125), error);
                        if ui.button("Try again").clicked() {
                            self.install_update(ctx, update.clone());
                        }
                    }
                }
            });
    }
}

impl eframe::App for ViewerApp {
    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        let ctx = ui.ctx().clone();
        self.poll_decoder(&ctx);
        self.poll_update_check();
        self.poll_update_install(&ctx);
        self.handle_shortcuts(&ctx);
        self.advance_animation(&ctx);
        let canvas = ui.max_rect();
        self.image_panel(&ctx, ui, canvas);
        if !self.preferences.fullscreen {
            self.overlay_controls(&ctx, ui, canvas);
        }
        self.update_prompt(&ctx);
        self.delete_prompt(&ctx);
    }

    fn save(&mut self, storage: &mut dyn eframe::Storage) {
        eframe::set_value(storage, STORAGE_KEY, &self.preferences);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        Color32::from_rgb(17, 18, 20).to_normalized_gamma_f32()
    }
}

fn start_update_check(
    ctx: egui::Context,
    ignored_update: Option<String>,
) -> Receiver<Option<AvailableUpdate>> {
    let (sender, receiver) = mpsc::channel();
    if !platform::update_check_enabled() {
        return receiver;
    }
    thread::Builder::new()
        .name("spectral-update-check".to_owned())
        .spawn(move || {
            let update = fetch_available_update(ignored_update.as_deref())
                .ok()
                .flatten();
            let _ = sender.send(update);
            ctx.request_repaint();
        })
        .expect("failed to start update checker");
    receiver
}

fn fetch_available_update(ignored_update: Option<&str>) -> Result<Option<AvailableUpdate>, String> {
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .map_err(|error| error.to_string())?;
    let release = client
        .get(LATEST_RELEASE_URL)
        .header(
            reqwest::header::USER_AGENT,
            format!("{APP_NAME}/{CURRENT_VERSION}"),
        )
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| error.to_string())?
        .json::<GithubRelease>()
        .map_err(|error| error.to_string())?;
    available_update_from_release(release, ignored_update, platform::SELF_UPDATE_SUPPORTED)
}

fn available_update_from_release(
    release: GithubRelease,
    ignored_update: Option<&str>,
    want_installer: bool,
) -> Result<Option<AvailableUpdate>, String> {
    if ignored_update == Some(release.tag_name.as_str()) {
        return Ok(None);
    }

    let latest = semver::Version::parse(release.tag_name.trim_start_matches(['v', 'V']))
        .map_err(|error| error.to_string())?;
    let current = semver::Version::parse(CURRENT_VERSION).map_err(|error| error.to_string())?;
    if latest <= current {
        return Ok(None);
    }

    let installer = if want_installer {
        let asset = release
            .assets
            .iter()
            .find(|asset| asset.name.to_ascii_lowercase().ends_with(".exe"))
            .ok_or("the release does not contain a Windows installer")?;
        let sha256 = asset
            .digest
            .as_deref()
            .and_then(|digest| digest.strip_prefix("sha256:"))
            .ok_or("the Windows installer does not have a SHA-256 digest")?
            .to_owned();
        Some(UpdateInstaller {
            download_url: asset.browser_download_url.clone(),
            sha256,
        })
    } else {
        None
    };
    let page_url = if release.html_url.is_empty() {
        format!(
            "https://github.com/lummasharp/Spectral-Viewer/releases/tag/{}",
            release.tag_name
        )
    } else {
        release.html_url
    };
    Ok(Some(AvailableUpdate {
        tag: release.tag_name,
        version: latest.to_string(),
        page_url,
        installer,
    }))
}

fn download_and_launch_update(update: &AvailableUpdate) -> Result<(), String> {
    let installer = update
        .installer
        .as_ref()
        .ok_or("This platform installs updates through its package manager.")?;
    let installer_path =
        std::env::temp_dir().join(format!("SpectralViewer-Setup-{}.exe", update.version));
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(120))
        .build()
        .map_err(|error| error.to_string())?;
    let bytes = client
        .get(&installer.download_url)
        .header(
            reqwest::header::USER_AGENT,
            format!("{APP_NAME}/{CURRENT_VERSION}"),
        )
        .send()
        .and_then(reqwest::blocking::Response::error_for_status)
        .map_err(|error| format!("Could not download update: {error}"))?
        .bytes()
        .map_err(|error| format!("Could not read update: {error}"))?;

    let actual = format!("{:x}", Sha256::digest(&bytes));
    if !actual.eq_ignore_ascii_case(&installer.sha256) {
        return Err("The downloaded update failed its security check.".to_owned());
    }

    fs::write(&installer_path, &bytes)
        .map_err(|error| format!("Could not save update: {error}"))?;
    launch_update_installer(&installer_path)
}

fn launch_update_installer(path: &Path) -> Result<(), String> {
    let mut command = Command::new(path);
    command.args([
        "/VERYSILENT",
        "/SUPPRESSMSGBOXES",
        "/NORESTART",
        "/CLOSEAPPLICATIONS",
        "/AUTOLAUNCH=1",
    ]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x0800_0000);
    }
    command
        .spawn()
        .map(|_| ())
        .map_err(|error| format!("Could not start update installer: {error}"))
}

fn decoder_worker(
    ctx: egui::Context,
    foreground: Receiver<PathBuf>,
    preload: Receiver<PathBuf>,
    results: Sender<DecodeResult>,
) {
    loop {
        let (mut path, is_foreground) = match foreground.try_recv() {
            Ok(path) => (path, true),
            Err(TryRecvError::Disconnected) => match preload.recv() {
                Ok(path) => (path, false),
                Err(_) => break,
            },
            Err(TryRecvError::Empty) => match preload.recv_timeout(Duration::from_millis(20)) {
                Ok(path) => (path, false),
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => match foreground.recv() {
                    Ok(path) => (path, true),
                    Err(_) => break,
                },
            },
        };
        if is_foreground {
            while let Ok(newer_path) = foreground.try_recv() {
                path = newer_path;
            }
        }
        let result = load_color_image(&path);
        if results.send(DecodeResult { path, result }).is_err() {
            break;
        }
        ctx.request_repaint();
    }
}

fn load_color_image(path: &Path) -> Result<DecodedImage, String> {
    if !path.is_file() {
        return Err("the path is not a file".to_owned());
    }

    let file_size = fs::metadata(path).map_err(|error| error.to_string())?.len();
    if has_extension(path, "svg") {
        return load_svg(path, file_size);
    }
    if has_extension(path, "avif") {
        return load_avif(path, file_size);
    }
    let orientation = read_exif_orientation(path);
    let reader = ImageReader::open(path)
        .map_err(|error| error.to_string())?
        .with_guessed_format()
        .map_err(|error| error.to_string())?;
    let format = reader.format();
    if let Some(animated) = format.and_then(|format| load_animation(path, format, file_size)) {
        return Ok(animated);
    }
    let decoded = apply_exif_orientation(
        reader.decode().map_err(|error| error.to_string())?,
        orientation,
    );
    let color_mode = color_mode_name(decoded.color()).to_owned();
    let rgba = decoded.to_rgba8();
    let (width, height) = rgba.dimensions();
    let width = usize::try_from(width).map_err(|_| "image width is too large")?;
    let height = usize::try_from(height).map_err(|_| "image height is too large")?;
    let bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or("image dimensions are too large")?;
    let color_image = ColorImage::from_rgba_unmultiplied([width, height], rgba.as_raw());
    Ok(DecodedImage {
        frames: still_frame(color_image),
        size: vec2(width as f32, height as f32),
        bytes,
        metadata: ImageMetadata {
            width,
            height,
            format: format_name(format),
            color_mode,
            file_size,
        },
    })
}

fn still_frame(image: ColorImage) -> Frames {
    Frames::from([Frame {
        image: Arc::new(image),
        delay: Duration::ZERO,
    }])
}

/// Decodes every frame of an animated GIF or WebP. Returns `None` for still images,
/// unsupported formats, decode errors and animations too large for the cache, so the
/// caller falls back to a normal single-frame decode.
fn load_animation(path: &Path, format: ImageFormat, file_size: u64) -> Option<DecodedImage> {
    let reader = BufReader::new(fs::File::open(path).ok()?);
    let frames = match format {
        ImageFormat::Gif => GifDecoder::new(reader).ok()?.into_frames(),
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(reader).ok()?;
            if !decoder.has_animation() {
                return None;
            }
            decoder.into_frames()
        }
        _ => return None,
    };

    let mut decoded = Vec::new();
    let mut bytes = 0usize;
    for frame in frames {
        let frame = frame.ok()?;
        let (numer, denom) = frame.delay().numer_denom_ms();
        let delay = Duration::from_millis(u64::from(numer / denom.max(1)));
        let buffer = frame.into_buffer();
        bytes = bytes.checked_add(buffer.as_raw().len())?;
        // shortcut: oversized animations show only their first frame; stream frames if that matters.
        if bytes > CACHE_MAX_BYTES {
            return None;
        }
        let (width, height) = buffer.dimensions();
        decoded.push(Frame {
            image: Arc::new(ColorImage::from_rgba_unmultiplied(
                [width as usize, height as usize],
                buffer.as_raw(),
            )),
            delay: if delay < MIN_FRAME_DELAY {
                DEFAULT_FRAME_DELAY
            } else {
                delay
            },
        });
    }
    if decoded.len() < 2 {
        return None;
    }

    let [width, height] = decoded[0].image.size;
    Some(DecodedImage {
        size: vec2(width as f32, height as f32),
        bytes,
        metadata: ImageMetadata {
            width,
            height,
            format: format!("{} ({} frames)", format_name(Some(format)), decoded.len()),
            color_mode: "RGBA 8-bit".to_owned(),
            file_size,
        },
        frames: decoded.into(),
    })
}

fn load_avif(path: &Path, file_size: u64) -> Result<DecodedImage, String> {
    let data = fs::read(path).map_err(|error| error.to_string())?;
    let image = avif_decode::Decoder::from_avif(&data)
        .and_then(avif_decode::Decoder::to_image)
        .map_err(|error| error.to_string())?;
    let (width, height, rgba) = match image {
        avif_decode::Image::Rgb8(image) => (
            image.width(),
            image.height(),
            image
                .pixels()
                .flat_map(|pixel| [pixel.r, pixel.g, pixel.b, 255])
                .collect(),
        ),
        avif_decode::Image::Rgba8(image) => (
            image.width(),
            image.height(),
            image
                .pixels()
                .flat_map(|pixel| [pixel.r, pixel.g, pixel.b, pixel.a])
                .collect(),
        ),
        avif_decode::Image::Gray8(image) => (
            image.width(),
            image.height(),
            image
                .pixels()
                .flat_map(|pixel| {
                    let value = pixel.value();
                    [value, value, value, 255]
                })
                .collect(),
        ),
        avif_decode::Image::Rgb16(image) => (
            image.width(),
            image.height(),
            image
                .pixels()
                .flat_map(|pixel| {
                    [
                        (pixel.r >> 8) as u8,
                        (pixel.g >> 8) as u8,
                        (pixel.b >> 8) as u8,
                        255,
                    ]
                })
                .collect(),
        ),
        avif_decode::Image::Rgba16(image) => (
            image.width(),
            image.height(),
            image
                .pixels()
                .flat_map(|pixel| {
                    [
                        (pixel.r >> 8) as u8,
                        (pixel.g >> 8) as u8,
                        (pixel.b >> 8) as u8,
                        (pixel.a >> 8) as u8,
                    ]
                })
                .collect(),
        ),
        avif_decode::Image::Gray16(image) => (
            image.width(),
            image.height(),
            image
                .pixels()
                .flat_map(|pixel| {
                    let value = (pixel.value() >> 8) as u8;
                    [value, value, value, 255]
                })
                .collect(),
        ),
    };
    decoded_from_rgba(rgba, width, height, "AVIF", "RGBA 8-bit", file_size)
}

fn load_svg(path: &Path, file_size: u64) -> Result<DecodedImage, String> {
    let mut options = resvg::usvg::Options {
        resources_dir: path.parent().map(Path::to_owned),
        ..Default::default()
    };
    options.fontdb_mut().load_system_fonts();
    let data = fs::read(path).map_err(|error| error.to_string())?;
    let tree = resvg::usvg::Tree::from_data(&data, &options).map_err(|error| error.to_string())?;
    let size = tree.size().to_int_size();
    let mut pixmap = resvg::tiny_skia::Pixmap::new(size.width(), size.height())
        .ok_or("SVG dimensions are too large")?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::default(),
        &mut pixmap.as_mut(),
    );
    let mut rgba = pixmap.take();
    unpremultiply_rgba(&mut rgba);
    decoded_from_rgba(
        rgba,
        size.width() as usize,
        size.height() as usize,
        "SVG",
        "RGBA 8-bit",
        file_size,
    )
}

fn decoded_from_rgba(
    rgba: Vec<u8>,
    width: usize,
    height: usize,
    format: &str,
    color_mode: &str,
    file_size: u64,
) -> Result<DecodedImage, String> {
    let bytes = width
        .checked_mul(height)
        .and_then(|pixels| pixels.checked_mul(4))
        .ok_or("image dimensions are too large")?;
    if rgba.len() != bytes {
        return Err("decoded image buffer has an unexpected size".to_owned());
    }
    Ok(DecodedImage {
        frames: still_frame(ColorImage::from_rgba_unmultiplied([width, height], &rgba)),
        size: vec2(width as f32, height as f32),
        bytes,
        metadata: ImageMetadata {
            width,
            height,
            format: format.to_owned(),
            color_mode: color_mode.to_owned(),
            file_size,
        },
    })
}

fn unpremultiply_rgba(rgba: &mut [u8]) {
    for pixel in rgba.chunks_exact_mut(4) {
        let alpha = pixel[3] as u16;
        if alpha > 0 && alpha < 255 {
            for channel in &mut pixel[..3] {
                *channel = ((*channel as u16 * 255) / alpha).min(255) as u8;
            }
        }
    }
}

fn read_exif_orientation(path: &Path) -> u32 {
    let Ok(file) = fs::File::open(path) else {
        return 1;
    };
    let Ok(exif) = exif::Reader::new().read_from_container(&mut BufReader::new(file)) else {
        return 1;
    };
    exif.get_field(exif::Tag::Orientation, exif::In::PRIMARY)
        .and_then(|field| field.value.get_uint(0))
        .unwrap_or(1)
}

fn apply_exif_orientation(image: DynamicImage, orientation: u32) -> DynamicImage {
    match orientation {
        2 => image.fliph(),
        3 => image.rotate180(),
        4 => image.flipv(),
        5 => image.rotate90().fliph(),
        6 => image.rotate90(),
        7 => image.rotate270().fliph(),
        8 => image.rotate270(),
        _ => image,
    }
}

fn has_extension(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}

fn format_name(format: Option<ImageFormat>) -> String {
    format
        .map(|format| format!("{format:?}").to_uppercase())
        .unwrap_or_else(|| "UNKNOWN".to_owned())
}

fn color_mode_name(color: ColorType) -> &'static str {
    match color {
        ColorType::L8 => "Grayscale 8-bit",
        ColorType::La8 => "Grayscale + Alpha 8-bit",
        ColorType::Rgb8 => "RGB 8-bit",
        ColorType::Rgba8 => "RGBA 8-bit",
        ColorType::L16 => "Grayscale 16-bit",
        ColorType::La16 => "Grayscale + Alpha 16-bit",
        ColorType::Rgb16 => "RGB 16-bit",
        ColorType::Rgba16 => "RGBA 16-bit",
        ColorType::Rgb32F => "RGB 32-bit float",
        ColorType::Rgba32F => "RGBA 32-bit float",
        _ => "Unknown color mode",
    }
}

fn display_name(path: &Path) -> String {
    path.file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.display().to_string())
}

fn format_file_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KB", "MB", "GB", "TB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

fn images_in_same_folder(path: &Path) -> Vec<PathBuf> {
    let Some(parent) = path.parent() else {
        return vec![path.to_owned()];
    };
    let Ok(entries) = fs::read_dir(parent) else {
        return vec![path.to_owned()];
    };

    let mut images: Vec<_> = entries
        .filter_map(Result::ok)
        .map(|entry| entry.path())
        .filter(|candidate| candidate.is_file() && is_supported_extension(candidate))
        .collect();
    images.sort_by(|left, right| {
        left.file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .to_lowercase()
            .cmp(
                &right
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_lowercase(),
            )
    });
    images
}

fn is_supported_extension(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| {
            IMAGE_EXTENSIONS
                .iter()
                .any(|supported| extension.eq_ignore_ascii_case(supported))
        })
}

fn toolbar_scale(canvas_width: f32) -> f32 {
    ((canvas_width - TOOLBAR_MARGIN * 2.0) / TOOLBAR_WIDTH).clamp(0.5, 1.0)
}

fn wrapped_index(current: usize, direction: isize, len: usize) -> usize {
    (current as isize + direction).rem_euclid(len as isize) as usize
}

fn fit_zoom(image_size: Vec2, canvas_size: Vec2, padding: f32) -> f32 {
    let usable = (canvas_size - Vec2::splat(padding * 2.0)).max(Vec2::splat(1.0));
    (usable.x / image_size.x)
        .min(usable.y / image_size.y)
        .min(1.0)
        .clamp(MIN_ZOOM, MAX_ZOOM)
}

fn wheel_zoom_factor(events: &[Event]) -> f32 {
    let exponent: f32 = events
        .iter()
        .filter_map(|event| match event {
            Event::MouseWheel { unit, delta, .. } => Some(match unit {
                MouseWheelUnit::Point => delta.y * 0.002,
                MouseWheelUnit::Line => delta.y * 0.12,
                MouseWheelUnit::Page => delta.y * 0.5,
            }),
            _ => None,
        })
        .sum();
    exponent.exp()
}

fn paint_checkerboard(painter: &egui::Painter, image_rect: Rect, canvas: Rect) {
    let visible = image_rect.intersect(canvas);
    if visible.is_negative() {
        return;
    }

    painter.rect_filled(visible, 0.0, Color32::from_rgb(48, 50, 54));
    let start_x = checker_index(visible.left(), canvas.left());
    let end_x = checker_index(visible.right(), canvas.left()) + 1;
    let start_y = checker_index(visible.top(), canvas.top());
    let end_y = checker_index(visible.bottom(), canvas.top()) + 1;

    for y in start_y..end_y {
        for x in start_x..end_x {
            if (x + y).rem_euclid(2) == 0 {
                let tile = Rect::from_min_size(
                    canvas.left_top() + vec2(x as f32 * CHECKER_SIZE, y as f32 * CHECKER_SIZE),
                    Vec2::splat(CHECKER_SIZE),
                )
                .intersect(visible);
                painter.rect_filled(tile, 0.0, Color32::from_rgb(66, 69, 74));
            }
        }
    }
}

fn checker_index(position: f32, canvas_origin: f32) -> i32 {
    ((position - canvas_origin) / CHECKER_SIZE).floor() as i32
}

fn transformed_size(size: Vec2, quarter_turns: u8) -> Vec2 {
    if quarter_turns.is_multiple_of(2) {
        size
    } else {
        vec2(size.y, size.x)
    }
}

fn transformed_uv(position: Pos2, transform: ViewTransform) -> Pos2 {
    let mut uv = position;
    if transform.flip_horizontal {
        uv.x = 1.0 - uv.x;
    }
    if transform.flip_vertical {
        uv.y = 1.0 - uv.y;
    }
    for _ in 0..transform.quarter_turns {
        uv = pos2(uv.y, 1.0 - uv.x);
    }
    uv
}

fn paint_transformed_image(
    painter: &egui::Painter,
    texture: &TextureHandle,
    rect: Rect,
    transform: ViewTransform,
) {
    let normalized = [
        pos2(0.0, 0.0),
        pos2(1.0, 0.0),
        pos2(1.0, 1.0),
        pos2(0.0, 1.0),
    ];
    let positions = [
        rect.left_top(),
        rect.right_top(),
        rect.right_bottom(),
        rect.left_bottom(),
    ];
    let mut mesh = Mesh::with_texture(texture.id());
    mesh.vertices = positions
        .into_iter()
        .zip(normalized)
        .map(|(pos, normalized)| Vertex {
            pos,
            uv: transformed_uv(normalized, transform),
            color: Color32::WHITE,
        })
        .collect();
    mesh.indices = vec![0, 1, 2, 0, 2, 3];
    painter.add(Shape::mesh(mesh));
}

#[cfg(test)]
mod tests {
    use super::{
        DecodedImage, GithubAsset, GithubRelease, ImageCache, ImageDecoder, Preferences,
        UpdateInstallState, ViewTransform, ViewerApp, apply_exif_orientation,
        available_update_from_release, checker_index, fit_zoom, format_file_size,
        images_in_same_folder, is_supported_extension, still_frame, toolbar_scale,
        transformed_size, transformed_uv, unpremultiply_rgba, wheel_zoom_factor, wrapped_index,
    };
    use eframe::egui::{
        Color32, ColorImage, Event, Modifiers, MouseWheelUnit, TouchPhase, pos2, vec2,
    };
    use std::{collections::HashSet, fs, path::Path};

    #[test]
    fn supported_extensions_are_case_insensitive() {
        assert!(is_supported_extension(Path::new("photo.JPEG")));
        assert!(is_supported_extension(Path::new("photo.webp")));
        assert!(is_supported_extension(Path::new("photo.avif")));
        assert!(is_supported_extension(Path::new("drawing.svg")));
        assert!(!is_supported_extension(Path::new("notes.txt")));
    }

    #[test]
    fn exif_orientation_rotates_pixels_before_display() {
        let image = image::DynamicImage::ImageRgba8(image::RgbaImage::new(640, 480));
        assert_eq!(apply_exif_orientation(image, 6).width(), 480);
    }

    #[test]
    fn svg_pixels_are_unpremultiplied_before_upload() {
        let mut pixel = [64, 32, 16, 128];
        unpremultiply_rgba(&mut pixel);
        assert_eq!(pixel, [127, 63, 31, 128]);
    }

    #[test]
    fn navigation_wraps_in_both_directions() {
        assert_eq!(wrapped_index(2, 1, 3), 0);
        assert_eq!(wrapped_index(0, -1, 3), 2);
        assert_eq!(wrapped_index(1, 1, 3), 2);
    }

    #[test]
    fn fit_zoom_keeps_large_images_inside_the_padded_canvas() {
        assert_eq!(
            fit_zoom(vec2(2000.0, 1000.0), vec2(1000.0, 700.0), 50.0),
            0.45
        );
        assert_eq!(fit_zoom(vec2(200.0, 100.0), vec2(1000.0, 700.0), 50.0), 1.0);
    }

    #[test]
    fn raw_wheel_zoom_is_symmetric_and_not_repeated_across_frames() {
        let wheel = |delta| Event::MouseWheel {
            unit: MouseWheelUnit::Point,
            delta: vec2(0.0, delta),
            modifiers: Modifiers::NONE,
            phase: TouchPhase::Move,
        };
        let zoom_in = wheel_zoom_factor(&[wheel(120.0)]);
        let zoom_out = wheel_zoom_factor(&[wheel(-120.0)]);

        assert!((zoom_in * zoom_out - 1.0).abs() < 0.000_001);
        assert_eq!(wheel_zoom_factor(&[]), 1.0);
        assert!(zoom_in < 1.3);
    }

    #[test]
    fn checker_alignment_is_anchored_to_the_canvas() {
        assert_eq!(checker_index(25.0, 1.0), 2);
        assert_eq!(checker_index(25.0, 7.0), 1);
    }

    #[test]
    fn rotation_swaps_display_dimensions_on_odd_turns() {
        assert_eq!(transformed_size(vec2(640.0, 480.0), 0), vec2(640.0, 480.0));
        assert_eq!(transformed_size(vec2(640.0, 480.0), 1), vec2(480.0, 640.0));
        assert_eq!(transformed_size(vec2(640.0, 480.0), 2), vec2(640.0, 480.0));
    }

    #[test]
    fn view_transform_maps_texture_coordinates_without_modifying_pixels() {
        let rotated = ViewTransform {
            quarter_turns: 1,
            ..Default::default()
        };
        assert_eq!(transformed_uv(pos2(0.0, 0.0), rotated), pos2(0.0, 1.0));

        let flipped = ViewTransform {
            flip_horizontal: true,
            ..Default::default()
        };
        assert_eq!(transformed_uv(pos2(0.0, 0.0), flipped), pos2(1.0, 0.0));
    }

    #[test]
    fn rotation_preserves_zoom_pan_and_fit_state() {
        let mut app = ViewerApp {
            texture: None,
            frames: super::Frames::from([]),
            frame_index: 0,
            next_frame_time: 0.0,
            image_size: vec2(640.0, 480.0),
            current_path: None,
            folder_images: Vec::new(),
            current_index: None,
            zoom: 3.5,
            pan: vec2(120.0, -45.0),
            fit_requested: false,
            error: None,
            transform: ViewTransform::default(),
            preferences: Preferences::default(),
            decoder: ImageDecoder::new(eframe::egui::Context::default()),
            cache: ImageCache::default(),
            pending_preloads: HashSet::new(),
            loading: false,
            image_metadata: None,
            update_results: std::sync::mpsc::channel().1,
            available_update: None,
            update_install_results: std::sync::mpsc::channel().1,
            update_install_sender: std::sync::mpsc::channel().0,
            update_install_state: UpdateInstallState::Idle,
            pending_delete: None,
            delete_error: None,
        };

        app.rotate_clockwise();

        assert_eq!(app.transform.quarter_turns, 1);
        assert_eq!(app.zoom, 3.5);
        assert_eq!(app.pan, vec2(120.0, -45.0));
        assert!(!app.fit_requested);

        app.rotate_counterclockwise();
        app.rotate_counterclockwise();
        assert_eq!(app.transform.quarter_turns, 3);

        app.zoom_centered(2.0);
        assert_eq!(app.zoom, 7.0);
        assert_eq!(app.pan, vec2(240.0, -90.0));
    }

    #[test]
    fn toolbar_shrinks_only_when_the_window_is_too_narrow() {
        assert_eq!(toolbar_scale(1000.0), 1.0);
        assert!(toolbar_scale(480.0) < 1.0);
        assert!(super::TOOLBAR_WIDTH * toolbar_scale(480.0) <= 480.0 - 24.0);
    }

    #[test]
    fn animated_gifs_decode_every_frame_with_browser_style_delays() {
        use image::{Delay, Frame, Rgba, RgbaImage, codecs::gif::GifEncoder};

        let path =
            std::env::temp_dir().join(format!("spectral-viewer-anim-{}.gif", std::process::id()));
        {
            let mut encoder = GifEncoder::new(fs::File::create(&path).unwrap());
            for (color, delay_ms) in [([255, 0, 0, 255], 0), ([0, 0, 255, 255], 250)] {
                let pixels = RgbaImage::from_pixel(4, 3, Rgba(color));
                encoder
                    .encode_frame(Frame::from_parts(
                        pixels,
                        0,
                        0,
                        Delay::from_numer_denom_ms(delay_ms, 1),
                    ))
                    .unwrap();
            }
        }

        let decoded = super::load_color_image(&path).unwrap();
        fs::remove_file(&path).unwrap();

        assert_eq!(decoded.frames.len(), 2);
        assert_eq!(decoded.size, vec2(4.0, 3.0));
        assert_eq!(decoded.frames[0].delay, super::DEFAULT_FRAME_DELAY);
        assert_eq!(decoded.frames[1].delay.as_millis(), 250);
        assert_eq!(
            decoded.frames[1].image.pixels[0],
            Color32::from_rgb(0, 0, 255)
        );
        assert_eq!(decoded.metadata.format, "GIF (2 frames)");
    }

    #[test]
    fn folder_images_are_filtered_and_sorted_case_insensitively() {
        let directory =
            std::env::temp_dir().join(format!("spectral-viewer-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&directory);
        fs::create_dir(&directory).unwrap();
        for name in ["z.png", "A.jpg", "middle.txt"] {
            fs::write(directory.join(name), []).unwrap();
        }

        let images = images_in_same_folder(&directory.join("A.jpg"));
        let names: Vec<_> = images
            .iter()
            .map(|path| path.file_name().unwrap().to_string_lossy().into_owned())
            .collect();

        assert_eq!(names, ["A.jpg", "z.png"]);
        fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn image_cache_evicts_the_least_recently_used_entry() {
        let mut cache = ImageCache::default();
        let decoded = || DecodedImage {
            frames: still_frame(ColorImage::new([1, 1], vec![Color32::WHITE])),
            size: vec2(1.0, 1.0),
            bytes: 4,
            metadata: super::ImageMetadata {
                width: 1,
                height: 1,
                format: "PNG".to_owned(),
                color_mode: "RGBA 8-bit".to_owned(),
                file_size: 4,
            },
        };

        for index in 0..16 {
            cache.insert(format!("{index}.png").into(), decoded());
        }
        assert!(cache.get(Path::new("0.png")).is_some());
        cache.insert("16.png".into(), decoded());

        assert!(cache.get(Path::new("0.png")).is_some());
        assert!(cache.get(Path::new("1.png")).is_none());
        assert!(cache.get(Path::new("16.png")).is_some());
    }

    #[test]
    fn file_sizes_use_compact_binary_units() {
        assert_eq!(format_file_size(999), "999 B");
        assert_eq!(format_file_size(1024), "1.0 KB");
        assert_eq!(format_file_size(2_621_440), "2.5 MB");
    }

    #[test]
    fn update_check_uses_newer_installer_release() {
        let release = GithubRelease {
            tag_name: "v999.0.0".to_owned(),
            html_url: String::new(),
            assets: vec![GithubAsset {
                name: "SpectralViewer-Setup-999.0.0.exe".to_owned(),
                browser_download_url: "https://example.com/installer.exe".to_owned(),
                digest: Some(format!("sha256:{}", "a".repeat(64))),
            }],
        };

        let update = available_update_from_release(release, None, true)
            .unwrap()
            .unwrap();
        assert_eq!(update.tag, "v999.0.0");
        let installer = update.installer.unwrap();
        assert_eq!(installer.download_url, "https://example.com/installer.exe");
        assert_eq!(installer.sha256, "a".repeat(64));
    }

    #[test]
    fn update_check_without_installer_links_to_the_release_page() {
        let release = GithubRelease {
            tag_name: "v999.0.0".to_owned(),
            html_url: String::new(),
            assets: Vec::new(),
        };

        let update = available_update_from_release(release, None, false)
            .unwrap()
            .unwrap();
        assert!(update.installer.is_none());
        assert_eq!(
            update.page_url,
            "https://github.com/lummasharp/Spectral-Viewer/releases/tag/v999.0.0"
        );
    }

    #[test]
    fn ignored_release_stays_ignored_until_the_tag_changes() {
        let release = || GithubRelease {
            tag_name: "v999.0.0".to_owned(),
            html_url: String::new(),
            assets: vec![GithubAsset {
                name: "SpectralViewer-Setup-999.0.0.exe".to_owned(),
                browser_download_url: "https://example.com/installer.exe".to_owned(),
                digest: Some(format!("sha256:{}", "a".repeat(64))),
            }],
        };

        assert!(
            available_update_from_release(release(), Some("v999.0.0"), true)
                .unwrap()
                .is_none()
        );
        assert!(
            available_update_from_release(release(), Some("v998.0.0"), true)
                .unwrap()
                .is_some()
        );
    }
}
