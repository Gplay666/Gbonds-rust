//! Album art for the details pane.
//!
//! Art is read from the track's embedded pictures first and from common cover
//! files next to the audio file second. Decoding happens on a small worker
//! thread so browsing the library never waits for a large JPEG. The pane can
//! draw shape-matched ASCII, half-block pixels, or use the terminal's native
//! image protocol through `ratatui-image`.
//!
//! Colors are processed in linear RGB with a saturation boost and an unsharp
//! mask. Disc and spin modes sample the texture through perspective and
//! lighting, and tracks without art get a generated cover so the pane never
//! falls back to a flat placeholder.

use std::collections::{HashMap, VecDeque};
use std::env;
use std::f32::consts::TAU;
use std::io::IsTerminal;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use image::imageops::FilterType;
use image::{DynamicImage, GenericImageView, RgbaImage};
use lofty::file::TaggedFileExt;
use lofty::picture::PictureType;
use lofty::probe::Probe;
use ratatui::layout::Rect;
use ratatui::style::{Color, Style};
use ratatui::Frame;
use ratatui_image::picker::cap_parser::QueryStdioOptions;
use ratatui_image::picker::{Capability, Picker, ProtocolType};
use ratatui_image::protocol::kitty::StatefulKitty;
use ratatui_image::protocol::{StatefulProtocol, StatefulProtocolType};
use ratatui_image::StatefulImage;

use crate::theme::Theme;

const TEXTURE_SIZE: u32 = 256;
const COVER_CACHE_LIMIT: usize = 12;
/// One phase per 1.9 degrees keeps a full turn visually continuous at the
/// terminal's redraw cadence while staying cheap to encode.
const HD_PHASES: u32 = 192;
const HD_MIN_INTERVAL: Duration = Duration::from_millis(50);
const SPIN_SPEED: f32 = 0.95;
const TRANSITION_SECONDS: f32 = 0.68;

/// Lower frame rates also slow the motion, so the animation does not jump
/// between distant angles and spends proportionally fewer resources.
fn rotation_speed(fps: u8) -> f32 {
    let scale = (fps.max(1) as f32 / 20.0).clamp(0.25, 2.0);
    SPIN_SPEED * scale
}
/// Terminal cells are roughly twice as tall as they are wide.
const CELL_ASPECT: f32 = 0.5;

const FOLDER_COVERS: &[&str] = &[
    "cover.jpg",
    "cover.jpeg",
    "cover.png",
    "cover.webp",
    "folder.jpg",
    "folder.jpeg",
    "folder.png",
    "folder.webp",
    "front.jpg",
    "front.jpeg",
    "front.png",
    "front.webp",
    "album.jpg",
    "album.jpeg",
    "album.png",
    "album.webp",
];

/// Shape-aware 6-region ASCII glyph dictionary: [top-L, top-R, mid-L, mid-R, bot-L, bot-R].
/// Matching a 2x3 brightness vector per terminal cell recovers diagonal edges, curves, faces, and
/// text with far more clarity than a 1D luminance ramp, while still using only foreground glyphs.
struct ShapeGlyph {
    ch: char,
    w: [f32; 6],
}

const SHAPE_GLYPHS: &[ShapeGlyph] = &[
    ShapeGlyph {
        ch: '.',
        w: [0.00, 0.00, 0.00, 0.00, 0.18, 0.18],
    },
    ShapeGlyph {
        ch: ',',
        w: [0.00, 0.00, 0.00, 0.00, 0.12, 0.30],
    },
    ShapeGlyph {
        ch: '`',
        w: [0.28, 0.04, 0.00, 0.00, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '\'',
        w: [0.16, 0.24, 0.00, 0.00, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '"',
        w: [0.34, 0.34, 0.00, 0.00, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '^',
        w: [0.36, 0.36, 0.10, 0.10, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '_',
        w: [0.00, 0.00, 0.00, 0.00, 0.48, 0.48],
    },
    ShapeGlyph {
        ch: '-',
        w: [0.00, 0.00, 0.34, 0.34, 0.00, 0.00],
    },
    ShapeGlyph {
        ch: '~',
        w: [0.08, 0.08, 0.36, 0.36, 0.04, 0.04],
    },
    ShapeGlyph {
        ch: ':',
        w: [0.06, 0.06, 0.28, 0.28, 0.22, 0.22],
    },
    ShapeGlyph {
        ch: ';',
        w: [0.04, 0.04, 0.26, 0.26, 0.24, 0.36],
    },
    ShapeGlyph {
        ch: '=',
        w: [0.06, 0.06, 0.52, 0.52, 0.14, 0.14],
    },
    ShapeGlyph {
        ch: '/',
        w: [0.05, 0.58, 0.28, 0.34, 0.58, 0.05],
    },
    ShapeGlyph {
        ch: '\\',
        w: [0.58, 0.05, 0.34, 0.28, 0.05, 0.58],
    },
    ShapeGlyph {
        ch: '|',
        w: [0.28, 0.28, 0.42, 0.42, 0.28, 0.28],
    },
    ShapeGlyph {
        ch: '!',
        w: [0.34, 0.34, 0.36, 0.36, 0.24, 0.24],
    },
    ShapeGlyph {
        ch: '(',
        w: [0.12, 0.42, 0.46, 0.10, 0.12, 0.42],
    },
    ShapeGlyph {
        ch: ')',
        w: [0.42, 0.12, 0.10, 0.46, 0.42, 0.12],
    },
    ShapeGlyph {
        ch: '[',
        w: [0.58, 0.22, 0.56, 0.06, 0.58, 0.22],
    },
    ShapeGlyph {
        ch: ']',
        w: [0.22, 0.58, 0.06, 0.56, 0.22, 0.58],
    },
    ShapeGlyph {
        ch: '<',
        w: [0.08, 0.46, 0.52, 0.12, 0.08, 0.46],
    },
    ShapeGlyph {
        ch: '>',
        w: [0.46, 0.08, 0.12, 0.52, 0.46, 0.08],
    },
    ShapeGlyph {
        ch: 'r',
        w: [0.06, 0.08, 0.58, 0.42, 0.48, 0.06],
    },
    ShapeGlyph {
        ch: '7',
        w: [0.64, 0.68, 0.14, 0.52, 0.36, 0.14],
    },
    ShapeGlyph {
        ch: 'L',
        w: [0.56, 0.04, 0.56, 0.06, 0.68, 0.58],
    },
    ShapeGlyph {
        ch: 'J',
        w: [0.06, 0.56, 0.08, 0.56, 0.54, 0.64],
    },
    ShapeGlyph {
        ch: 'T',
        w: [0.68, 0.68, 0.32, 0.32, 0.28, 0.28],
    },
    ShapeGlyph {
        ch: 'Y',
        w: [0.62, 0.62, 0.44, 0.44, 0.26, 0.26],
    },
    ShapeGlyph {
        ch: 'v',
        w: [0.06, 0.06, 0.54, 0.54, 0.38, 0.38],
    },
    ShapeGlyph {
        ch: 'n',
        w: [0.06, 0.06, 0.62, 0.62, 0.52, 0.52],
    },
    ShapeGlyph {
        ch: 'u',
        w: [0.04, 0.04, 0.52, 0.52, 0.64, 0.64],
    },
    ShapeGlyph {
        ch: 'c',
        w: [0.06, 0.06, 0.62, 0.34, 0.58, 0.38],
    },
    ShapeGlyph {
        ch: 'o',
        w: [0.08, 0.08, 0.62, 0.62, 0.60, 0.60],
    },
    ShapeGlyph {
        ch: 'd',
        w: [0.08, 0.62, 0.58, 0.68, 0.62, 0.68],
    },
    ShapeGlyph {
        ch: 'b',
        w: [0.62, 0.08, 0.68, 0.58, 0.68, 0.62],
    },
    ShapeGlyph {
        ch: 'p',
        w: [0.10, 0.08, 0.68, 0.58, 0.66, 0.24],
    },
    ShapeGlyph {
        ch: 'q',
        w: [0.08, 0.10, 0.58, 0.68, 0.24, 0.66],
    },
    ShapeGlyph {
        ch: 'P',
        w: [0.76, 0.64, 0.74, 0.54, 0.58, 0.08],
    },
    ShapeGlyph {
        ch: 'F',
        w: [0.76, 0.68, 0.72, 0.48, 0.56, 0.06],
    },
    ShapeGlyph {
        ch: '+',
        w: [0.16, 0.16, 0.62, 0.62, 0.20, 0.20],
    },
    ShapeGlyph {
        ch: '*',
        w: [0.56, 0.56, 0.58, 0.58, 0.14, 0.14],
    },
    ShapeGlyph {
        ch: 'X',
        w: [0.68, 0.68, 0.66, 0.66, 0.68, 0.68],
    },
    ShapeGlyph {
        ch: 'H',
        w: [0.70, 0.70, 0.80, 0.80, 0.70, 0.70],
    },
    ShapeGlyph {
        ch: '%',
        w: [0.78, 0.42, 0.56, 0.56, 0.42, 0.78],
    },
    ShapeGlyph {
        ch: '#',
        w: [0.80, 0.80, 0.88, 0.88, 0.80, 0.80],
    },
    ShapeGlyph {
        ch: 'M',
        w: [0.88, 0.88, 0.86, 0.86, 0.74, 0.74],
    },
    ShapeGlyph {
        ch: 'W',
        w: [0.74, 0.74, 0.86, 0.86, 0.88, 0.88],
    },
    ShapeGlyph {
        ch: '@',
        w: [0.92, 0.92, 0.98, 0.98, 0.92, 0.92],
    },
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoverAnimation {
    #[default]
    Static,
    Spin,
    Disc,
}

impl CoverAnimation {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "static" | "still" | "off" | "glow" => Some(Self::Static),
            "spin" | "rotate" | "rotating" | "3d" => Some(Self::Spin),
            "disc" | "vinyl" => Some(Self::Disc),
            _ => None,
        }
    }

    pub fn from_env() -> Self {
        env::var("GBONDS_COVER")
            .ok()
            .and_then(|value| Self::parse(&value))
            .unwrap_or_default()
    }

    pub fn next(self) -> Self {
        match self {
            Self::Static => Self::Spin,
            Self::Spin => Self::Disc,
            Self::Disc => Self::Static,
        }
    }

    pub fn previous(self) -> Self {
        match self {
            Self::Static => Self::Disc,
            Self::Spin => Self::Static,
            Self::Disc => Self::Spin,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Static => "static",
            Self::Spin => "spin",
            Self::Disc => "disc",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CoverRender {
    #[default]
    Ascii,
    Pixel,
    Hd,
}

impl CoverRender {
    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_lowercase().as_str() {
            "ascii" | "text" | "shape" => Some(Self::Ascii),
            "pixel" | "halfblock" | "blocks" => Some(Self::Pixel),
            "hd" | "graphics" | "native" => Some(Self::Hd),
            _ => None,
        }
    }

    pub fn from_env() -> Self {
        env::var("GBONDS_COVER_RENDER")
            .ok()
            .and_then(|value| Self::parse(&value))
            .unwrap_or_default()
    }

    pub fn next(self) -> Self {
        match self {
            Self::Ascii => Self::Pixel,
            Self::Pixel => Self::Hd,
            Self::Hd => Self::Ascii,
        }
    }

    pub fn previous(self) -> Self {
        match self {
            Self::Ascii => Self::Hd,
            Self::Pixel => Self::Ascii,
            Self::Hd => Self::Pixel,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Ascii => "ascii",
            Self::Pixel => "pixel",
            Self::Hd => "hd",
        }
    }
}

#[derive(Clone, Copy)]
struct CoverCell {
    ch: char,
    fg: Color,
    bg: Option<Color>,
}

impl Default for CoverCell {
    fn default() -> Self {
        Self {
            ch: ' ',
            fg: Color::Reset,
            bg: None,
        }
    }
}

impl CoverCell {
    fn color(linear: [f32; 3]) -> Color {
        let [r, g, b] = linear_to_rgb(linear);
        Color::Rgb(r, g, b)
    }
}

pub struct CoverTexture {
    size: u32,
    /// Linear RGB pixels in 0.0..=1.0.
    pixels: Vec<[f32; 3]>,
    accent: [f32; 3],
}

impl CoverTexture {
    fn from_image(image: &DynamicImage, seed: u64) -> Self {
        let (width, height) = image.dimensions();
        let side = width.min(height).max(1);
        let cropped = image.crop_imm((width - side) / 2, (height - side) / 2, side, side);
        let resized = cropped
            .resize_exact(TEXTURE_SIZE, TEXTURE_SIZE, FilterType::Lanczos3)
            .to_rgba8();

        let mut raw = Vec::with_capacity((TEXTURE_SIZE * TEXTURE_SIZE) as usize);
        let mut bright_colors: Vec<[f32; 3]> = Vec::new();
        for pixel in resized.pixels() {
            let mut color = [
                srgb_to_linear(pixel[0]),
                srgb_to_linear(pixel[1]),
                srgb_to_linear(pixel[2]),
            ];
            color = boost_saturation(color, 1.22);
            raw.push(color);

            let max = color[0].max(color[1]).max(color[2]);
            let min = color[0].min(color[1]).min(color[2]);
            let saturation = if max > 0.05 { (max - min) / max } else { 0.0 };
            if max > 0.18 && saturation > 0.22 {
                bright_colors.push(color);
            }
        }

        let pixels = sharpen_linear(&raw, TEXTURE_SIZE as usize, TEXTURE_SIZE as usize, 0.55);
        let accent = extract_accent(&bright_colors, seed);
        Self {
            size: TEXTURE_SIZE,
            pixels,
            accent,
        }
    }

    /// Generated art for tracks without a picture. The colors are stable per
    /// track and deliberately saturated so they read well in a terminal.
    fn procedural(seed: u64) -> Self {
        let hue1 = ((seed % 360) as f32) / 360.0;
        let hue2 = (hue1 + 0.36) % 1.0;
        let color1 = hsv_to_linear(hue1, 0.78, 0.85);
        let color2 = hsv_to_linear(hue2, 0.82, 0.75);

        let mut pixels = Vec::with_capacity((TEXTURE_SIZE * TEXTURE_SIZE) as usize);
        let half = TEXTURE_SIZE as f32 * 0.5;
        for y in 0..TEXTURE_SIZE {
            for x in 0..TEXTURE_SIZE {
                let nx = (x as f32 - half) / half;
                let ny = (y as f32 - half) / half;
                let radius = (nx * nx + ny * ny).sqrt();
                let angle = ny.atan2(nx);
                let swirl = ((radius * 7.5 - angle * 2.0).sin() * 0.5 + 0.5).powf(1.4);
                let ring = ((radius * 14.0).cos() * 0.5 + 0.5) * 0.35;
                let t = (swirl * 0.75 + ring).clamp(0.0, 1.0);
                let radial = (1.05 - radius * 0.65).clamp(0.15, 1.0);
                pixels.push([
                    (color1[0] * (1.0 - t) + color2[0] * t) * radial,
                    (color1[1] * (1.0 - t) + color2[1] * t) * radial,
                    (color1[2] * (1.0 - t) + color2[2] * t) * radial,
                ]);
            }
        }
        Self {
            size: TEXTURE_SIZE,
            pixels,
            accent: color1,
        }
    }

    fn sample_uv(&self, u: f32, v: f32) -> [f32; 3] {
        let size = self.size as f32;
        let fx = (u.clamp(0.0, 0.9999) * (size - 1.0)).clamp(0.0, size - 1.001);
        let fy = (v.clamp(0.0, 0.9999) * (size - 1.0)).clamp(0.0, size - 1.001);
        let x0 = fx as u32;
        let y0 = fy as u32;
        let x1 = (x0 + 1).min(self.size - 1);
        let y1 = (y0 + 1).min(self.size - 1);
        let tx = fx - x0 as f32;
        let ty = fy - y0 as f32;

        let stride = self.size as usize;
        let c00 = self.pixels[y0 as usize * stride + x0 as usize];
        let c10 = self.pixels[y0 as usize * stride + x1 as usize];
        let c01 = self.pixels[y1 as usize * stride + x0 as usize];
        let c11 = self.pixels[y1 as usize * stride + x1 as usize];

        let mut out = [0.0; 3];
        for channel in 0..3 {
            let top = c00[channel] * (1.0 - tx) + c10[channel] * tx;
            let bottom = c01[channel] * (1.0 - tx) + c11[channel] * tx;
            out[channel] = top * (1.0 - ty) + bottom * ty;
        }
        out
    }

    fn raster(&self, width: u32, height: u32, animation: CoverAnimation, angle: f32) -> RgbaImage {
        let width = width.max(1);
        let height = height.max(1);
        let half_width = width as f32 * 0.5;
        let half_height = height as f32 * 0.5;
        let projection = if animation == CoverAnimation::Spin {
            spin_projection_extent()
        } else {
            1.0
        };
        let scale = (half_width.min(half_height) * 0.95 / projection).max(0.001);
        RgbaImage::from_fn(width, height, |x, y| {
            let (color, coverage) = sample_mode(
                self,
                (x as f32 + 0.5 - half_width) / scale,
                (half_height - y as f32 - 0.5) / scale,
                angle,
                animation,
            );
            let alpha = (coverage * 255.0).round() as u8;
            if alpha == 0 {
                return image::Rgba([0, 0, 0, 0]);
            }
            let [r, g, b] = linear_to_rgb(color);
            image::Rgba([r, g, b, alpha])
        })
    }
}

fn seed_from_key(key: &str) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325_u64;
    for byte in key.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

struct CoverRequest {
    key: String,
    path: Option<PathBuf>,
    seed: u64,
}

struct CoverLoaded {
    key: String,
    texture: Arc<CoverTexture>,
}

enum CoverCommand {
    Load(CoverRequest),
    Shutdown,
}

struct CoverLoader {
    tx: Option<Sender<CoverCommand>>,
    rx: Receiver<CoverLoaded>,
    join: Option<JoinHandle<()>>,
}

impl CoverLoader {
    fn spawn() -> Self {
        let (tx, request_rx) = mpsc::channel::<CoverCommand>();
        let (result_tx, rx) = mpsc::channel::<CoverLoaded>();
        let join = thread::Builder::new()
            .name("gbonds-cover".to_string())
            .spawn(move || {
                while let Ok(command) = request_rx.recv() {
                    let mut request = match command {
                        CoverCommand::Shutdown => break,
                        CoverCommand::Load(request) => request,
                    };
                    let mut stop = false;
                    while let Ok(command) = request_rx.try_recv() {
                        match command {
                            CoverCommand::Shutdown => {
                                stop = true;
                                break;
                            }
                            CoverCommand::Load(newer) => request = newer,
                        }
                    }
                    if stop {
                        break;
                    }
                    let texture = request
                        .path
                        .as_deref()
                        .and_then(|path| load_texture(path, request.seed))
                        .unwrap_or_else(|| CoverTexture::procedural(request.seed));
                    if result_tx
                        .send(CoverLoaded {
                            key: request.key,
                            texture: Arc::new(texture),
                        })
                        .is_err()
                    {
                        break;
                    }
                }
            })
            .ok();
        Self {
            tx: Some(tx),
            rx,
            join,
        }
    }

    fn request(&self, key: String, path: Option<PathBuf>, seed: u64) {
        if let Some(tx) = self.tx.as_ref() {
            let _ = tx.send(CoverCommand::Load(CoverRequest { key, path, seed }));
        }
    }

    fn drain(&self) -> Vec<CoverLoaded> {
        self.rx.try_iter().collect()
    }

    fn shutdown(&mut self) {
        if let Some(tx) = self.tx.take() {
            let _ = tx.send(CoverCommand::Shutdown);
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ProtocolKey {
    generation: u64,
    width: u16,
    height: u16,
    phase: u32,
    animation: CoverAnimation,
}

pub struct CoverState {
    pub animation: CoverAnimation,
    pub render: CoverRender,
    picker: Picker,
    loader: CoverLoader,
    cache: HashMap<String, Arc<CoverTexture>>,
    cache_order: VecDeque<String>,
    texture: Option<Arc<CoverTexture>>,
    target_key: Option<String>,
    loading: bool,
    angle: f32,
    angular_velocity: f32,
    transition_t: f32,
    transition_seed: u64,
    generation: u64,
    protocol: Option<StatefulProtocol>,
    protocol_key: Option<ProtocolKey>,
    hd_id: u32,
    hd_flip: bool,
    hd_updated: Instant,
    last_tick: Instant,
}

impl CoverState {
    pub fn new(animation: CoverAnimation, render: CoverRender) -> Self {
        Self {
            animation,
            render,
            picker: Picker::halfblocks(),
            loader: CoverLoader::spawn(),
            cache: HashMap::new(),
            cache_order: VecDeque::new(),
            texture: None,
            target_key: None,
            loading: false,
            angle: 0.0,
            angular_velocity: 0.0,
            transition_t: 1.0,
            transition_seed: 1,
            generation: 0,
            protocol: None,
            protocol_key: None,
            hd_id: rand::random::<u32>().max(1),
            hd_flip: false,
            hd_updated: Instant::now(),
            last_tick: Instant::now(),
        }
    }

    pub fn detect_graphics(&mut self) {
        if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
            return;
        }
        let options = QueryStdioOptions {
            timeout_ms: 250,
            ..Default::default()
        };
        if let Ok(picker) = Picker::from_query_stdio_with_options(options) {
            self.picker = picker;
            self.protocol = None;
            self.protocol_key = None;
        }
    }

    pub fn hd_available(&self) -> bool {
        self.picker.protocol_type() != ProtocolType::Halfblocks
    }

    pub fn hd_protocol_label(&self) -> &'static str {
        match self.picker.protocol_type() {
            ProtocolType::Kitty => "kitty",
            ProtocolType::Sixel => "sixel",
            ProtocolType::Iterm2 => "iterm2",
            ProtocolType::Halfblocks => "none",
        }
    }

    pub fn render_label(&self) -> &'static str {
        match self.render {
            CoverRender::Ascii => "ascii",
            CoverRender::Pixel => "pixel",
            CoverRender::Hd if self.hd_available() => "hd",
            CoverRender::Hd => "hd>pixel",
        }
    }

    pub fn status_label(&self) -> String {
        let render = match self.render {
            CoverRender::Hd if self.hd_available() => format!("hd/{}", self.hd_protocol_label()),
            other => other.label().to_string(),
        };
        format!("{} · {}", self.animation.label(), render)
    }

    pub fn cycle_animation(&mut self) -> CoverAnimation {
        self.set_animation(self.animation.next());
        self.animation
    }

    pub fn cycle_render(&mut self) -> CoverRender {
        self.set_render(self.render.next());
        self.render
    }

    pub fn set_animation(&mut self, animation: CoverAnimation) {
        if self.animation == animation {
            return;
        }
        self.animation = animation;
        self.protocol = None;
        self.protocol_key = None;
    }

    pub fn set_render(&mut self, render: CoverRender) {
        if self.render == render {
            return;
        }
        self.render = render;
        self.protocol = None;
        self.protocol_key = None;
    }

    pub fn set_target(&mut self, key: Option<String>, path: Option<PathBuf>) {
        if key == self.target_key {
            return;
        }
        self.target_key = key.clone();
        self.texture = None;
        self.loading = false;
        self.generation = self.generation.wrapping_add(1);
        self.protocol = None;
        self.protocol_key = None;

        let Some(key) = key else {
            return;
        };
        if let Some(texture) = self.cache.get(&key).cloned() {
            self.touch_cache(&key);
            self.texture = Some(texture);
            self.begin_transition(seed_from_key(&key));
            return;
        }
        self.loading = true;
        let seed = seed_from_key(&key);
        self.loader.request(key, path, seed);
    }

    pub fn tick(&mut self, playing: bool, fps: u8) {
        for loaded in self.loader.drain() {
            self.insert_cache(loaded.key.clone(), Arc::clone(&loaded.texture));
            if self.target_key.as_deref() == Some(loaded.key.as_str()) {
                self.texture = Some(loaded.texture);
                self.loading = false;
                self.protocol = None;
                self.protocol_key = None;
                self.begin_transition(seed_from_key(&loaded.key));
            }
        }

        let now = Instant::now();
        let delta = now
            .duration_since(self.last_tick)
            .as_secs_f32()
            .clamp(0.0, 0.25);
        self.last_tick = now;

        let target_velocity = if playing && self.animation != CoverAnimation::Static {
            rotation_speed(fps)
        } else {
            0.0
        };
        let decay = (-delta / 0.32).exp();
        self.angular_velocity = target_velocity + (self.angular_velocity - target_velocity) * decay;
        self.angle = (self.angle + self.angular_velocity * delta) % TAU;
        if self.transition_t < 1.0 {
            self.transition_t = (self.transition_t + delta / TRANSITION_SECONDS).min(1.0);
        }
    }

    pub fn shutdown(&mut self) {
        self.loader.shutdown();
    }

    fn begin_transition(&mut self, seed: u64) {
        self.transition_seed = seed ^ 0xa5a5;
        self.transition_t = 0.0;
    }

    fn touch_cache(&mut self, key: &str) {
        if let Some(index) = self.cache_order.iter().position(|item| item == key) {
            self.cache_order.remove(index);
        }
        self.cache_order.push_back(key.to_string());
    }

    fn insert_cache(&mut self, key: String, texture: Arc<CoverTexture>) {
        self.touch_cache(&key);
        self.cache.insert(key, texture);
        while self.cache.len() > COVER_CACHE_LIMIT {
            let Some(oldest) = self.cache_order.pop_front() else {
                break;
            };
            self.cache.remove(&oldest);
        }
    }

    pub fn render(&mut self, frame: &mut Frame, area: Rect, theme: &Theme) {
        if area.width == 0 || area.height == 0 {
            return;
        }
        let render = match self.render {
            CoverRender::Hd if self.hd_available() => CoverRender::Hd,
            CoverRender::Hd => CoverRender::Pixel,
            other => other,
        };
        let Some(texture) = self.texture.clone() else {
            self.render_placeholder(frame, area, theme);
            return;
        };
        match render {
            CoverRender::Hd => self.render_hd(frame, area, &texture),
            CoverRender::Ascii => self.render_cells(frame, area, &texture, false),
            CoverRender::Pixel => self.render_cells(frame, area, &texture, true),
        }
    }

    fn render_cells(
        &self,
        frame: &mut Frame,
        area: Rect,
        texture: &CoverTexture,
        half_blocks: bool,
    ) {
        let width = area.width as usize;
        let height = area.height as usize;
        let mut cells = vec![CoverCell::default(); width * height];
        let cx = width as f32 * 0.5;
        let cy = height as f32 * 0.5;
        let projection = if self.animation == CoverAnimation::Spin {
            spin_projection_extent()
        } else {
            1.0
        };
        let scale = (height as f32 * 0.5).min(width as f32 * 0.5 * CELL_ASPECT) * 0.95 / projection;
        let scale = scale.max(0.001);

        if half_blocks {
            render_half_blocks(&mut cells, width, height, cx, cy, scale, texture, self);
        } else {
            render_shape_ascii(&mut cells, width, height, cx, cy, scale, texture, self);
        }
        if self.transition_t < 0.999 {
            apply_particle_transition(
                &mut cells,
                width,
                height,
                self.transition_t,
                self.transition_seed,
            );
        }

        let buffer = frame.buffer_mut();
        for y in 0..area.height {
            for x in 0..area.width {
                let Some(cell) = buffer.cell_mut((area.x + x, area.y + y)) else {
                    continue;
                };
                let source = cells[y as usize * width + x as usize];
                let symbol = source.ch.to_string();
                cell.set_symbol(&symbol);
                cell.set_fg(source.fg);
                cell.set_bg(source.bg.unwrap_or(Color::Reset));
            }
        }
    }

    /// Keep a bounded pair of kitty image ids. Retransmitting an id replaces
    /// its terminal-side pixels, and flipping ids makes every placeholder cell
    /// differ from the previous frame so the diff redraws the whole cover.
    fn hd_protocol(&self, image: DynamicImage, id: u32) -> StatefulProtocol {
        if self.picker.protocol_type() != ProtocolType::Kitty {
            return self.picker.new_resize_protocol(image);
        }
        let capabilities = self.picker.capabilities();
        let protocol = StatefulProtocolType::Kitty(StatefulKitty::new(
            id,
            self.picker.tmux_detected(),
            capabilities.contains(&Capability::KittyCompression),
            capabilities.contains(&Capability::KittySharedMemory),
        ));
        StatefulProtocol::new(image, self.picker.font_size(), None, protocol)
    }

    fn render_hd(&mut self, frame: &mut Frame, area: Rect, texture: &CoverTexture) {
        let font = self.picker.font_size();
        let font_width = font.width.max(1) as u32;
        let font_height = font.height.max(1) as u32;
        let side_pixels = (area.width as u32 * font_width)
            .min(area.height as u32 * font_height)
            .max(1);
        let width = (side_pixels / font_width).clamp(1, area.width as u32) as u16;
        let height = (side_pixels / font_height).clamp(1, area.height as u32) as u16;
        let target = Rect::new(
            area.x + (area.width - width) / 2,
            area.y + (area.height - height) / 2,
            width,
            height,
        );
        let phase = if self.animation == CoverAnimation::Static {
            0
        } else {
            ((self.angle.rem_euclid(TAU) / TAU) * HD_PHASES as f32) as u32 % HD_PHASES
        };
        let key = ProtocolKey {
            generation: self.generation,
            width: target.width,
            height: target.height,
            phase,
            animation: self.animation,
        };
        if self.protocol_key != Some(key) {
            let same_surface = self.protocol_key.as_ref().is_some_and(|old| {
                old.generation == key.generation
                    && old.width == key.width
                    && old.height == key.height
                    && old.animation == key.animation
            });
            let throttled = same_surface && self.hd_updated.elapsed() < HD_MIN_INTERVAL;
            if !throttled {
                let side = (target.width as u32 * font_width)
                    .min(target.height as u32 * font_height)
                    .clamp(64, TEXTURE_SIZE * 2);
                let image = texture.raster(side, side, self.animation, self.angle);
                self.hd_flip = !self.hd_flip;
                let id = self.hd_id ^ u32::from(self.hd_flip);
                self.protocol = Some(self.hd_protocol(DynamicImage::ImageRgba8(image), id));
                self.protocol_key = Some(key);
                self.hd_updated = Instant::now();
            }
        }
        if let Some(protocol) = self.protocol.as_mut() {
            frame.render_stateful_widget(StatefulImage::default(), target, protocol);
        }
    }

    fn render_placeholder(&self, frame: &mut Frame, area: Rect, theme: &Theme) {
        let buffer = frame.buffer_mut();
        for y in area.y..area.bottom() {
            for x in area.x..area.right() {
                if let Some(cell) = buffer.cell_mut((x, y)) {
                    cell.set_symbol(" ");
                    cell.set_fg(Color::Reset);
                    cell.set_bg(Color::Reset);
                }
            }
        }
        let middle = area.y + area.height / 2;
        let note_line = if area.height >= 5 {
            Some(middle + 1)
        } else {
            None
        };
        draw_centered(frame, area, middle, "♪", Style::new().fg(theme.accent));
        if let Some(row) = note_line {
            draw_centered(frame, area, row, "loading art", theme.muted());
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_shape_ascii(
    cells: &mut [CoverCell],
    width: usize,
    height: usize,
    cx: f32,
    cy: f32,
    scale: f32,
    texture: &CoverTexture,
    state: &CoverState,
) {
    let step_x = CELL_ASPECT / scale;
    let step_y = 1.0 / scale;
    const SUB_OFFSETS: [(f32, f32); 6] = [
        (-0.25, 0.33),
        (0.25, 0.33),
        (-0.25, 0.00),
        (0.25, 0.00),
        (-0.25, -0.33),
        (0.25, -0.33),
    ];

    for row in 0..height {
        for col in 0..width {
            let bx = (col as f32 + 0.5 - cx) * step_x;
            let by = (cy - (row as f32 + 0.5)) * step_y;
            let mut sub_luma = [0.0f32; 6];
            let mut weighted_color = [0.0f32; 3];
            let mut total_weight = 0.0f32;
            let mut max_sub = 0.0f32;
            let mut coverage_sum = 0.0f32;

            for (index, &(ox, oy)) in SUB_OFFSETS.iter().enumerate() {
                let sample_x = bx + ox * step_x;
                let sample_y = by + oy * step_y;
                let (color, coverage) =
                    sample_mode(texture, sample_x, sample_y, state.angle, state.animation);
                coverage_sum += coverage;
                if coverage > 0.01 {
                    let value = (luma(color).powf(0.54) * coverage).clamp(0.0, 1.0);
                    sub_luma[index] = value;
                    max_sub = max_sub.max(value);
                    let weight = (value + 0.12) * coverage;
                    weighted_color[0] += color[0] * weight;
                    weighted_color[1] += color[1] * weight;
                    weighted_color[2] += color[2] * weight;
                    total_weight += weight;
                }
            }

            if coverage_sum < 0.35 || max_sub < 0.03 {
                continue;
            }

            let mut shaped = sub_luma;
            if max_sub > 0.08 {
                let inverse = 1.0 / max_sub;
                for value in &mut shaped {
                    let relative = *value * inverse;
                    *value = (relative.powf(1.55) * max_sub).clamp(0.0, 1.0);
                }
            }
            let ch = match_shape_glyph(&shaped);
            let inverse = 1.0 / total_weight.max(1e-5);
            let foreground = [
                (weighted_color[0] * inverse * 1.28).min(1.0),
                (weighted_color[1] * inverse * 1.28).min(1.0),
                (weighted_color[2] * inverse * 1.28).min(1.0),
            ];

            cells[row * width + col] = CoverCell {
                ch,
                fg: CoverCell::color(foreground),
                bg: None,
            };
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn render_half_blocks(
    cells: &mut [CoverCell],
    width: usize,
    height: usize,
    cx: f32,
    cy: f32,
    scale: f32,
    texture: &CoverTexture,
    state: &CoverState,
) {
    let step_x = CELL_ASPECT / scale;
    let step_y = 1.0 / scale;
    for row in 0..height {
        for col in 0..width {
            let x = (col as f32 + 0.5 - cx) * step_x;
            let y_top = (cy - (row as f32 + 0.25)) * step_y;
            let y_bottom = (cy - (row as f32 + 0.75)) * step_y;
            let (top, top_coverage) = sample_mode(texture, x, y_top, state.angle, state.animation);
            let (bottom, bottom_coverage) =
                sample_mode(texture, x, y_bottom, state.angle, state.animation);

            let top_visible = top_coverage > 0.04;
            let bottom_visible = bottom_coverage > 0.04;
            let cell = match (top_visible, bottom_visible) {
                (false, false) => CoverCell::default(),
                (true, false) => CoverCell {
                    ch: '▀',
                    fg: CoverCell::color(top),
                    bg: None,
                },
                (false, true) => CoverCell {
                    ch: '▄',
                    fg: CoverCell::color(bottom),
                    bg: None,
                },
                (true, true) => CoverCell {
                    ch: '▀',
                    fg: CoverCell::color(top),
                    bg: Some(CoverCell::color(bottom)),
                },
            };
            cells[row * width + col] = cell;
        }
    }
}

fn apply_particle_transition(
    cells: &mut [CoverCell],
    width: usize,
    height: usize,
    transition: f32,
    seed: u64,
) {
    let source = cells.to_vec();
    cells.fill(CoverCell::default());
    for row in 0..height {
        for col in 0..width {
            let cell = source[row * width + col];
            if cell.ch == ' ' {
                continue;
            }
            let hash = cell_hash(col as u32, row as u32, seed);
            let delay = (hash & 0xff) as f32 / 255.0 * 0.35;
            let local = ((transition - delay) / (1.0 - delay)).clamp(0.0, 1.0);
            let eased = smoothstep(local);
            if eased <= 0.02 {
                continue;
            }
            let angle = ((hash >> 8) & 0xffff) as f32 / 65535.0 * TAU;
            let radius = (0.28 + ((hash >> 24) & 0xff) as f32 / 255.0 * 0.85) * (1.0 - eased);
            let target_col =
                (col as f32 + angle.cos() * radius * (width as f32 * 0.22)).round() as isize;
            let target_row =
                (row as f32 + angle.sin() * radius * (height as f32 * 0.22)).round() as isize;
            if target_col < 0
                || target_col >= width as isize
                || target_row < 0
                || target_row >= height as isize
            {
                continue;
            }
            let destination = target_row as usize * width + target_col as usize;
            cells[destination] = CoverCell {
                ch: cell.ch,
                fg: scale_color(cell.fg, eased),
                bg: cell.bg.map(|color| scale_color(color, eased)),
            };
        }
    }
}

fn scale_color(color: Color, scale: f32) -> Color {
    match color {
        Color::Rgb(r, g, b) => Color::Rgb(
            (f32::from(r) * scale) as u8,
            (f32::from(g) * scale) as u8,
            (f32::from(b) * scale) as u8,
        ),
        other => other,
    }
}

fn sample_mode(
    texture: &CoverTexture,
    x: f32,
    y: f32,
    angle: f32,
    animation: CoverAnimation,
) -> ([f32; 3], f32) {
    match animation {
        CoverAnimation::Static => sample_static(texture, x, y),
        CoverAnimation::Spin => sample_spin(texture, x, y, angle),
        CoverAnimation::Disc => sample_disc(texture, x, y, angle),
    }
}

fn sample_static(texture: &CoverTexture, x: f32, y: f32) -> ([f32; 3], f32) {
    if x.abs() > 0.96 || y.abs() > 0.96 {
        return ([0.0; 3], 0.0);
    }
    let u = (x / 0.96) * 0.5 + 0.5;
    let v = 0.5 - (y / 0.96) * 0.5;
    (texture.sample_uv(u, v), 1.0)
}

fn sample_disc(texture: &CoverTexture, x: f32, y: f32, angle: f32) -> ([f32; 3], f32) {
    let radius_squared = x * x + y * y;
    if radius_squared > 1.0 {
        return ([0.0; 3], 0.0);
    }
    let radius = radius_squared.sqrt();
    if radius < 0.14 {
        return ([0.0; 3], 0.0);
    }
    if radius < 0.19 {
        return ([0.28, 0.30, 0.34], 0.9);
    }
    if radius > 0.96 {
        let rim = ((1.0 - radius) / 0.04).clamp(0.0, 1.0);
        return ([0.25 * rim, 0.28 * rim, 0.33 * rim], rim);
    }

    let ca = (-angle).cos();
    let sa = (-angle).sin();
    let rx = x * ca - y * sa;
    let ry = x * sa + y * ca;
    let u = rx * 0.5 + 0.5;
    let v = 0.5 - ry * 0.5;

    let mut color = texture.sample_uv(u, v);
    let groove = 0.92 + 0.08 * (radius * 38.0).sin();
    let light_angle = y.atan2(x) - 0.65;
    let specular = (light_angle.cos().abs()).powf(8.0) * 0.18 * (1.0 - (radius - 0.55).abs());
    for channel in &mut color {
        *channel = (*channel * groove + specular).clamp(0.0, 1.0);
    }
    (color, 1.0)
}

const SPIN_CAMERA_Z: f32 = 3.35;
const SPIN_HALF_FACE: f32 = 0.94;
const SPIN_HALF_DEPTH: f32 = 0.065;

fn spin_projection_extent() -> f32 {
    let radius = SPIN_HALF_FACE.hypot(SPIN_HALF_DEPTH);
    radius * SPIN_CAMERA_Z / (SPIN_CAMERA_Z - radius)
}

fn sample_spin(texture: &CoverTexture, x: f32, y: f32, angle: f32) -> ([f32; 3], f32) {
    let camera_z = SPIN_CAMERA_Z;
    let half_face = SPIN_HALF_FACE;
    let half_depth = SPIN_HALF_DEPTH;

    let mut dx = x;
    let dy = y;
    let mut dz = -camera_z;
    let inverse_length = 1.0 / (dx * dx + dy * dy + dz * dz).sqrt();
    dx *= inverse_length;
    let dy = dy * inverse_length;
    dz *= inverse_length;

    let cos = (-angle).cos();
    let sin = (-angle).sin();
    let origin_x = camera_z * sin;
    let origin_y = 0.0f32;
    let origin_z = camera_z * cos;

    let ray_x = dx * cos + dz * sin;
    let ray_y = dy;
    let ray_z = -dx * sin + dz * cos;

    let (tx0, tx1) = slab(origin_x, ray_x, -half_face, half_face);
    let (ty0, ty1) = slab(origin_y, ray_y, -half_face, half_face);
    let (tz0, tz1) = slab(origin_z, ray_z, -half_depth, half_depth);
    let t_enter = tx0.max(ty0).max(tz0);
    let t_exit = tx1.min(ty1).min(tz1);
    if t_enter > t_exit || t_exit < 0.0 {
        return ([0.0; 3], 0.0);
    }

    let t = t_enter.max(0.0);
    let hit_x = origin_x + ray_x * t;
    let hit_y = origin_y + ray_y * t;
    let hit_z = origin_z + ray_z * t;
    let epsilon = 0.004;

    if (hit_z - half_depth).abs() < epsilon {
        let u = (hit_x / half_face) * 0.5 + 0.5;
        let v = 0.5 - (hit_y / half_face) * 0.5;
        let mut color = texture.sample_uv(u, v);
        let light = 0.35 + 0.72 * angle.cos().abs();
        for channel in &mut color {
            *channel = (*channel * light).min(1.0);
        }
        (color, 1.0)
    } else if (hit_z + half_depth).abs() < epsilon {
        let u = 0.5 - (hit_x / half_face) * 0.5;
        let v = 0.5 - (hit_y / half_face) * 0.5;
        let mut color = texture.sample_uv(u, v);
        let light = 0.28 + 0.58 * angle.cos().abs();
        for channel in &mut color {
            *channel = (*channel * light * 0.85).min(1.0);
        }
        (color, 1.0)
    } else {
        let accent = texture.accent;
        (
            [
                (accent[0] * 0.85 + 0.25).min(1.0),
                (accent[1] * 0.85 + 0.25).min(1.0),
                (accent[2] * 0.85 + 0.25).min(1.0),
            ],
            1.0,
        )
    }
}

fn slab(origin: f32, direction: f32, min: f32, max: f32) -> (f32, f32) {
    if direction.abs() < 1e-6 {
        if origin >= min && origin <= max {
            (f32::NEG_INFINITY, f32::INFINITY)
        } else {
            (f32::INFINITY, f32::NEG_INFINITY)
        }
    } else {
        let inverse = 1.0 / direction;
        let t0 = (min - origin) * inverse;
        let t1 = (max - origin) * inverse;
        if t0 < t1 {
            (t0, t1)
        } else {
            (t1, t0)
        }
    }
}

fn match_shape_glyph(values: &[f32; 6]) -> char {
    let mut best = '.';
    let mut best_distance = f32::INFINITY;
    for glyph in SHAPE_GLYPHS {
        let mut distance = 0.0;
        for (value, weight) in values.iter().zip(glyph.w) {
            let difference = *value - weight;
            distance += difference * difference;
        }
        if distance < best_distance {
            best_distance = distance;
            best = glyph.ch;
        }
    }
    best
}

fn sharpen_linear(source: &[[f32; 3]], width: usize, height: usize, amount: f32) -> Vec<[f32; 3]> {
    let mut output = source.to_vec();
    if width < 3 || height < 3 {
        return output;
    }
    for y in 1..(height - 1) {
        for x in 1..(width - 1) {
            let center = source[y * width + x];
            let left = source[y * width + (x - 1)];
            let right = source[y * width + (x + 1)];
            let up = source[(y - 1) * width + x];
            let down = source[(y + 1) * width + x];
            let mut result = [0.0; 3];
            for channel in 0..3 {
                let average = (left[channel] + right[channel] + up[channel] + down[channel]) * 0.25;
                result[channel] =
                    (center[channel] + (center[channel] - average) * amount).clamp(0.0, 1.0);
            }
            output[y * width + x] = result;
        }
    }
    output
}

fn extract_accent(colors: &[[f32; 3]], seed: u64) -> [f32; 3] {
    if colors.is_empty() {
        let hue = ((seed % 360) as f32) / 360.0;
        return hsv_to_linear(hue, 0.75, 0.85);
    }
    let mut average = [0.0; 3];
    for color in colors {
        average[0] += color[0];
        average[1] += color[1];
        average[2] += color[2];
    }
    let count = colors.len() as f32;
    boost_saturation(
        [average[0] / count, average[1] / count, average[2] / count],
        1.35,
    )
}

fn srgb_to_linear(value: u8) -> f32 {
    let value = f32::from(value) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let encoded = if value <= 0.0031308 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

fn linear_to_rgb(color: [f32; 3]) -> [u8; 3] {
    [
        linear_to_srgb(color[0]),
        linear_to_srgb(color[1]),
        linear_to_srgb(color[2]),
    ]
}

fn luma(color: [f32; 3]) -> f32 {
    0.2126 * color[0] + 0.7152 * color[1] + 0.0722 * color[2]
}

fn boost_saturation(color: [f32; 3], factor: f32) -> [f32; 3] {
    let luminance = luma(color);
    [
        (luminance + (color[0] - luminance) * factor).clamp(0.0, 1.0),
        (luminance + (color[1] - luminance) * factor).clamp(0.0, 1.0),
        (luminance + (color[2] - luminance) * factor).clamp(0.0, 1.0),
    ]
}

fn hsv_to_linear(hue: f32, saturation: f32, value: f32) -> [f32; 3] {
    let hue_sector = (hue.fract() + 1.0).fract() * 6.0;
    let chroma = value * saturation;
    let x = chroma * (1.0 - ((hue_sector % 2.0) - 1.0).abs());
    let m = value - chroma;
    let (r, g, b) = match hue_sector as u32 {
        0 => (chroma, x, 0.0),
        1 => (x, chroma, 0.0),
        2 => (0.0, chroma, x),
        3 => (0.0, x, chroma),
        4 => (x, 0.0, chroma),
        _ => (chroma, 0.0, x),
    };
    [(r + m).powf(2.2), (g + m).powf(2.2), (b + m).powf(2.2)]
}

fn smoothstep(t: f32) -> f32 {
    t * t * (3.0 - 2.0 * t)
}

fn cell_hash(x: u32, y: u32, seed: u64) -> u64 {
    let mut value = seed ^ (u64::from(x) << 32) ^ u64::from(y);
    value = value.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    value ^= value >> 31;
    value = value.wrapping_mul(0x94d0_49bb_1331_11eb);
    value ^ (value >> 31)
}

fn draw_centered(frame: &mut Frame, area: Rect, row: u16, text: &str, style: Style) {
    if row < area.y || row >= area.bottom() {
        return;
    }
    let width = text.chars().count() as u16;
    if width > area.width {
        return;
    }
    let x = area.x + (area.width - width) / 2;
    let buffer = frame.buffer_mut();
    for (offset, ch) in text.chars().enumerate() {
        if let Some(cell) = buffer.cell_mut((x + offset as u16, row)) {
            cell.set_symbol(&ch.to_string());
            cell.set_style(style);
        }
    }
}

fn load_texture(path: &Path, seed: u64) -> Option<CoverTexture> {
    let image = embedded_picture(path).or_else(|| folder_picture(path))?;
    Some(CoverTexture::from_image(&image, seed))
}

fn embedded_picture(path: &Path) -> Option<DynamicImage> {
    let tagged = Probe::open(path)
        .ok()?
        .guess_file_type()
        .ok()?
        .read()
        .ok()?;
    for tag in tagged.tags() {
        let picture = tag
            .pictures()
            .iter()
            .find(|picture| picture.pic_type() == PictureType::CoverFront)
            .or_else(|| tag.pictures().first());
        let Some(picture) = picture else {
            continue;
        };
        if let Ok(image) = image::load_from_memory(picture.data()) {
            return Some(image);
        }
    }
    None
}

fn folder_picture(audio_path: &Path) -> Option<DynamicImage> {
    let directory = audio_path.parent()?;
    for name in FOLDER_COVERS {
        let path = directory.join(name);
        if path.is_file() {
            if let Ok(image) = image::open(&path) {
                return Some(image);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::Rgba;

    #[test]
    fn cover_texture_crops_to_a_square() {
        let image = DynamicImage::ImageRgba8(RgbaImage::from_pixel(300, 200, Rgba([1, 2, 3, 255])));
        let texture = CoverTexture::from_image(&image, 7);
        assert_eq!(texture.size, TEXTURE_SIZE);
        assert_eq!(texture.pixels.len(), (TEXTURE_SIZE * TEXTURE_SIZE) as usize);
        let sample = texture.sample_uv(0.5, 0.5);
        assert!(sample[0] > 0.0);
    }

    #[test]
    fn animated_rasters_have_transparent_corners_and_disc_hole() {
        let texture = CoverTexture::from_image(
            &DynamicImage::ImageRgba8(RgbaImage::from_pixel(64, 64, Rgba([200, 40, 20, 255]))),
            7,
        );
        for animation in [CoverAnimation::Spin, CoverAnimation::Disc] {
            let raster = texture.raster(96, 96, animation, 0.4);
            for (x, y) in [(0, 0), (95, 0), (0, 95), (95, 95)] {
                assert_eq!(raster.get_pixel(x, y)[3], 0, "{animation:?}");
            }
            assert_eq!(raster.get_pixel(68, 48)[3], 255, "{animation:?}");
        }
        let disc = texture.raster(96, 96, CoverAnimation::Disc, 0.0);
        assert_eq!(disc.get_pixel(48, 48)[3], 0);
    }

    #[test]
    fn static_cover_has_a_soft_transparent_edge() {
        let texture = CoverTexture::from_image(
            &DynamicImage::ImageRgba8(RgbaImage::from_pixel(32, 32, Rgba([10, 20, 30, 255]))),
            1,
        );
        let raster = texture.raster(96, 96, CoverAnimation::Static, 0.0);
        assert_eq!(raster.get_pixel(0, 0)[3], 0);
        assert_eq!(raster.get_pixel(48, 48)[3], 255);
    }

    #[test]
    fn procedural_cover_is_not_flat() {
        let texture = CoverTexture::procedural(3);
        let first = texture.sample_uv(0.25, 0.25);
        let second = texture.sample_uv(0.75, 0.75);
        assert!(first != second);
    }

    #[test]
    fn animation_cycles_through_all_modes() {
        let mut animation = CoverAnimation::Static;
        animation = animation.next();
        assert_eq!(animation, CoverAnimation::Spin);
        animation = animation.next();
        assert_eq!(animation, CoverAnimation::Disc);
        animation = animation.next();
        assert_eq!(animation, CoverAnimation::Static);

        let mut render = CoverRender::Ascii;
        render = render.next();
        assert_eq!(render, CoverRender::Pixel);
        render = render.next();
        assert_eq!(render, CoverRender::Hd);
        render = render.next();
        assert_eq!(render, CoverRender::Ascii);

        assert_eq!(CoverAnimation::Static.previous(), CoverAnimation::Disc);
        assert_eq!(CoverRender::Ascii.previous(), CoverRender::Hd);
    }

    #[test]
    fn rotation_speed_scales_with_the_frame_rate() {
        let speeds: Vec<f32> = [5, 10, 20, 30, 60]
            .into_iter()
            .map(rotation_speed)
            .collect();
        assert!(speeds.windows(2).all(|pair| pair[0] < pair[1]));
        assert_eq!(rotation_speed(20), SPIN_SPEED);
    }

    #[test]
    fn cover_modes_accept_command_names() {
        assert_eq!(
            CoverAnimation::parse("static"),
            Some(CoverAnimation::Static)
        );
        assert_eq!(CoverAnimation::parse("spin"), Some(CoverAnimation::Spin));
        assert_eq!(CoverAnimation::parse("rotate"), Some(CoverAnimation::Spin));
        assert_eq!(CoverAnimation::parse("vinyl"), Some(CoverAnimation::Disc));
        assert_eq!(CoverAnimation::parse("fast"), None);
        assert_eq!(CoverRender::parse("ascii"), Some(CoverRender::Ascii));
        assert_eq!(CoverRender::parse("blocks"), Some(CoverRender::Pixel));
        assert_eq!(CoverRender::parse("HD"), Some(CoverRender::Hd));
        assert_eq!(CoverRender::parse("crt"), None);
    }
}
