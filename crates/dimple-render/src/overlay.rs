//! GPU-backed screenshot overlay surface.

use std::cell::RefCell;
use std::marker::PhantomData;
use std::rc::Rc;

use dimple_core::{Annotation, Bitmap, PointI, RectI};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_ANTIALIAS_MODE_ALIASED, D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE,
    D2D1_BITMAP_OPTIONS_TARGET, D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE,
    D2D1_DRAW_TEXT_OPTIONS_NONE, D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_UNIT_MODE_PIXELS,
    ID2D1Bitmap, ID2D1Bitmap1, ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush,
    ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT,
    DWRITE_TEXT_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_LEADING, DWRITE_WORD_WRAPPING_NO_WRAP,
    IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISurface, IDXGISwapChain1,
};
use windows::core::Interface;
use windows::core::PCWSTR;

use crate::annotations::{
    AnnotationTarget, DrawScope, TextBitmapCache, create_annotation_brush,
    create_annotation_stroke, draw_annotations,
};
use crate::error::{RenderError, RenderResultExt};
use crate::gpu::{GpuContext, hwnd_value};

const CLEAR_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

const DIM_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.45,
};

const BORDER_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 1.0,
    g: 1.0,
    b: 1.0,
    a: 1.0,
};

const PREVIEW_BORDER_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.22,
    g: 0.62,
    b: 1.0,
    a: 1.0,
};

const HINT_BACKGROUND_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.72,
};

const HINT_TEXT: &str = "拖动框选 · 移动鼠标识别窗口与面板，点击选中 · Esc 取消";
const HINT_WIDTH: f32 = 640.0;
const HINT_HEIGHT: f32 = 40.0;
const HINT_TOP: f32 = 24.0;

const SWAP_CHAIN_BUFFER_COUNT: u32 = 2;
/// White inner frame width shared by selection borders and loupe markers.
const BORDER_WIDTH: i32 = 2;
/// Dark outer outline around selection borders and handles so they stay
/// visible on both white and dark content (mirrors the loupe frame).
const BORDER_OUTLINE_WIDTH: i32 = 1;
/// Total selection border footprint painted inside the selection.
const SELECTION_BORDER_WIDTH: i32 = BORDER_OUTLINE_WIDTH + BORDER_WIDTH;

// Pointer assist (magnifier + crosshair) geometry, ADR-0020 / ADR-0032.
/// Selectable magnifier levels for the content inside the fixed viewport
/// (ADR-0048 extends the original `6×–16×` set with smaller and larger steps).
pub const LOUPE_ZOOM_LEVELS: [i32; 10] = [2, 4, 6, 8, 10, 12, 16, 20, 24, 32];
pub const LOUPE_DEFAULT_ZOOM: i32 = 8;
/// Continuous runtime zoom range used by the wheel (ADR-0048).
pub const LOUPE_MIN_ZOOM: f32 = 2.0;
pub const LOUPE_MAX_ZOOM: f32 = 32.0;
/// Multiplicative zoom step per wheel notch in continuous mode.
const LOUPE_WHEEL_ZOOM_FACTOR: f32 = 1.2;
/// Base sample span at the default 8× zoom; the box itself never resizes.
const LOUPE_SPAN: i32 = 25;
const LOUPE_CONTENT_SIZE: i32 = LOUPE_SPAN * LOUPE_DEFAULT_ZOOM;
const LOUPE_PLACEMENT_OFFSET: i32 = 20;
const LOUPE_OUTLINE_WIDTH: i32 = 1;
const LOUPE_BORDER_WIDTH: i32 = 2;
const LOUPE_FRAME_WIDTH: i32 = LOUPE_OUTLINE_WIDTH + LOUPE_BORDER_WIDTH;
const LOUPE_INFO_HEIGHT: i32 = 44;
const LOUPE_INFO_TEXT_MARGIN: i32 = 12;
const LOUPE_SWATCH_SIZE: i32 = 16;
const LOUPE_SWATCH_GAP: i32 = 8;

/// Normalizes a configured zoom to the nearest selectable preset level.
pub fn normalize_loupe_zoom(zoom: i32) -> i32 {
    LOUPE_ZOOM_LEVELS
        .iter()
        .copied()
        .min_by_key(|level| (level - zoom).abs())
        .unwrap_or(LOUPE_DEFAULT_ZOOM)
}

/// Steps through the selectable zoom presets, clamping at either end.
pub fn stepped_loupe_zoom(current: i32, steps: i32) -> i32 {
    let current = normalize_loupe_zoom(current);
    let index = LOUPE_ZOOM_LEVELS
        .iter()
        .position(|level| *level == current)
        .unwrap_or(0) as i32;
    let next = (index + steps).clamp(0, LOUPE_ZOOM_LEVELS.len() as i32 - 1);
    LOUPE_ZOOM_LEVELS[next as usize]
}

/// Continuous wheel zoom (ADR-0048): multiplies by a fixed factor per notch
/// and clamps to the runtime range without snapping to presets.
pub fn continuous_loupe_zoom(current: f32, steps: i32) -> f32 {
    let current = if current.is_finite() {
        current.clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM)
    } else {
        LOUPE_DEFAULT_ZOOM as f32
    };
    if steps == 0 {
        return current;
    }
    let factor = LOUPE_WHEEL_ZOOM_FACTOR.powi(steps);
    (current * factor).clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM)
}

/// Largest source-pixel pan offset that keeps the target cell fully inside
/// the fixed magnifier viewport with a one-pixel margin.
pub fn loupe_offset_limit(zoom: f32) -> i32 {
    let zoom = zoom.clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM);
    ((LOUPE_CONTENT_SIZE as f32 / 2.0 - 1.0 - zoom / 2.0) / zoom)
        .floor()
        .max(0.0) as i32
}

/// Clamps a content pan offset to the range that keeps the target visible.
pub fn clamp_loupe_offset(offset: PointI, zoom: f32) -> PointI {
    let limit = loupe_offset_limit(zoom);
    PointI::new(offset.x.clamp(-limit, limit), offset.y.clamp(-limit, limit))
}

/// Pans the magnifier content by source pixels, clamping to the visible range.
pub fn stepped_loupe_offset(current: PointI, dx: i32, dy: i32, zoom: f32) -> PointI {
    clamp_loupe_offset(
        PointI::new(current.x.saturating_add(dx), current.y.saturating_add(dy)),
        zoom,
    )
}
const LOUPE_PANEL_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.118,
    g: 0.118,
    b: 0.118,
    a: 1.0,
};
const LOUPE_CROSSHAIR_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.184,
    g: 0.486,
    b: 0.965,
    a: 0.5,
};
const LOUPE_BORDER_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.184,
    g: 0.486,
    b: 0.965,
    a: 1.0,
};
const ASSIST_OUTLINE_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};
/// Dark outline color matching the loupe outer frame (`#1E1E1E`).
const BORDER_OUTLINE_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.118,
    g: 0.118,
    b: 0.118,
    a: 1.0,
};

/// Color text format shown in the magnifier readout.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LoupeColorFormat {
    #[default]
    Rgb,
    Hex,
    Hsl,
    Hsv,
}

impl LoupeColorFormat {
    pub const fn toggled(self) -> Self {
        match self {
            Self::Rgb => Self::Hex,
            Self::Hex => Self::Hsl,
            Self::Hsl => Self::Hsv,
            Self::Hsv => Self::Rgb,
        }
    }

    pub fn format(self, rgb: [u8; 3]) -> String {
        match self {
            Self::Rgb => format!("{}, {}, {}", rgb[0], rgb[1], rgb[2]),
            Self::Hex => format!("#{:02X}{:02X}{:02X}", rgb[0], rgb[1], rgb[2]),
            Self::Hsl => {
                let (hue, saturation, lightness) = rgb_to_hsl(rgb);
                format!("hsl({hue}, {saturation}%, {lightness}%)")
            }
            Self::Hsv => {
                let (hue, saturation, value) = rgb_to_hsv(rgb);
                format!("hsv({hue}, {saturation}%, {value}%)")
            }
        }
    }
}

fn rgb_to_hue(r: f64, g: f64, b: f64, max: f64, delta: f64) -> u16 {
    if delta <= f64::EPSILON {
        return 0;
    }
    let hue = if max == r {
        ((g - b) / delta) % 6.0
    } else if max == g {
        (b - r) / delta + 2.0
    } else {
        (r - g) / delta + 4.0
    } * 60.0;
    hue.rem_euclid(360.0).round() as u16 % 360
}

fn rgb_to_hsl(rgb: [u8; 3]) -> (u16, u8, u8) {
    let r = f64::from(rgb[0]) / 255.0;
    let g = f64::from(rgb[1]) / 255.0;
    let b = f64::from(rgb[2]) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let lightness = (max + min) / 2.0;
    let delta = max - min;
    let hue = rgb_to_hue(r, g, b, max, delta);
    if delta <= f64::EPSILON {
        return (0, 0, (lightness * 100.0).round().clamp(0.0, 100.0) as u8);
    }
    let saturation = if lightness > 0.5 {
        delta / (2.0 - max - min)
    } else {
        delta / (max + min)
    };
    (
        hue,
        (saturation * 100.0).round().clamp(0.0, 100.0) as u8,
        (lightness * 100.0).round().clamp(0.0, 100.0) as u8,
    )
}

fn rgb_to_hsv(rgb: [u8; 3]) -> (u16, u8, u8) {
    let r = f64::from(rgb[0]) / 255.0;
    let g = f64::from(rgb[1]) / 255.0;
    let b = f64::from(rgb[2]) / 255.0;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let delta = max - min;
    let hue = rgb_to_hue(r, g, b, max, delta);
    let saturation = if max <= f64::EPSILON {
        0.0
    } else {
        delta / max
    };
    (
        hue,
        (saturation * 100.0).round().clamp(0.0, 100.0) as u8,
        (max * 100.0).round().clamp(0.0, 100.0) as u8,
    )
}

/// The pixel the pointer assist is locked onto. It is the selection endpoint
/// being framed or resized rather than the raw pointer (which can sit inside a
/// grabbed handle), so the magnifier center always equals the crop endpoint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointerAssist {
    /// Overlay-local physical pixel at the center of the loupe.
    pub position: PointI,
    /// Physical desktop coordinates shown in the loupe readout.
    pub screen_position: PointI,
    /// Frozen-frame color at `position`.
    pub color: [u8; 3],
    pub color_format: LoupeColorFormat,
    /// Current session magnification of the content inside the fixed viewport
    /// (ADR-0032, continuous stepping in ADR-0048).
    pub zoom: f32,
    /// Source-pixel pan of the magnified content relative to the target pixel.
    pub offset: PointI,
}

/// A per-window swap chain and Direct2D context for a frozen screenshot.
///
/// The renderer draws in physical pixels. It is intended for a borderless
/// overlay whose client area is exactly the captured monitor rectangle.
/// Everything the overlay draws besides the frozen frame and hint bar.
///
/// Grouping the per-frame inputs keeps [`OverlayRenderer::render_annotated`]
/// stable as affordances grow (handles, selection outline, pointer assist).
pub struct OverlayScene<'a> {
    pub selection: Option<RectI>,
    pub preview: Option<RectI>,
    pub annotations: &'a [Annotation],
    pub draft: Option<&'a Annotation>,
    pub handles: &'a [RectI],
    pub selected_outline: Option<RectI>,
    pub pointer: Option<PointerAssist>,
    /// Toolbar rectangle in overlay coordinates; the magnifier never covers
    /// it (it would hide the loupe behind the toolbar window).
    pub toolbar: Option<RectI>,
}

pub struct OverlayRenderer {
    swap_chain: IDXGISwapChain1,
    context: ID2D1DeviceContext,
    target: Option<ID2D1Bitmap1>,
    frame: Option<ID2D1Bitmap>,
    width: u32,
    height: u32,
    dim_brush: ID2D1SolidColorBrush,
    border_brush: ID2D1SolidColorBrush,
    border_outline_brush: ID2D1SolidColorBrush,
    preview_border_brush: ID2D1SolidColorBrush,
    hint_background_brush: ID2D1SolidColorBrush,
    assist_outline_brush: ID2D1SolidColorBrush,
    loupe_panel_brush: ID2D1SolidColorBrush,
    loupe_crosshair_brush: ID2D1SolidColorBrush,
    loupe_border_brush: ID2D1SolidColorBrush,
    loupe_swatch_brush: ID2D1SolidColorBrush,
    annotation_brush: ID2D1SolidColorBrush,
    annotation_stroke: ID2D1StrokeStyle,
    /// Text bitmaps reused across repaints of this session (ADR-0043); dropped
    /// with the renderer, so a device rebuild starts empty.
    text_bitmaps: RefCell<TextBitmapCache>,
    d2d_factory: ID2D1Factory1,
    hint_format: IDWriteTextFormat,
    loupe_left_format: IDWriteTextFormat,
    hint: String,
    hint_text: Vec<u16>,
    _thread_affine: PhantomData<Rc<()>>,
}

impl OverlayRenderer {
    pub fn new(
        gpu: &GpuContext,
        hwnd: isize,
        width: u32,
        height: u32,
    ) -> Result<Self, RenderError> {
        validate_dimensions(width, height)?;

        // SAFETY: The GPU context and window are UI-thread-owned. The device
        // context is created for the requested D2D device and not shared
        // across threads.
        let context = unsafe {
            gpu.d2d_device()
                .CreateDeviceContext(D2D1_DEVICE_CONTEXT_OPTIONS_NONE)
        }
        .context("ID2D1Device::CreateDeviceContext")?;

        // We draw in physical pixels, independent of the monitor's DPI.
        // SAFETY: Both calls configure this fresh device context only.
        unsafe {
            context.SetDpi(96.0, 96.0);
            context.SetUnitMode(D2D1_UNIT_MODE_PIXELS);
        }

        let swap_chain = create_swap_chain(gpu, hwnd, width, height)?;

        let target = create_target(&context, &swap_chain)?;
        // SAFETY: The bitmap is a target created from this swap chain's back
        // buffer. SetTarget stores a COM reference.
        unsafe {
            context.SetTarget(&target);
        }

        // SAFETY: Brushes are created on this Direct2D context and are only
        // used while that context is alive.
        let dim_brush = unsafe { context.CreateSolidColorBrush(&DIM_COLOR, None) }
            .context("CreateSolidColorBrush(dim)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let border_brush = unsafe { context.CreateSolidColorBrush(&BORDER_COLOR, None) }
            .context("CreateSolidColorBrush(border)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let border_outline_brush =
            unsafe { context.CreateSolidColorBrush(&BORDER_OUTLINE_COLOR, None) }
                .context("CreateSolidColorBrush(border outline)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let preview_border_brush =
            unsafe { context.CreateSolidColorBrush(&PREVIEW_BORDER_COLOR, None) }
                .context("CreateSolidColorBrush(preview border)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let hint_background_brush =
            unsafe { context.CreateSolidColorBrush(&HINT_BACKGROUND_COLOR, None) }
                .context("CreateSolidColorBrush(hint background)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let assist_outline_brush =
            unsafe { context.CreateSolidColorBrush(&ASSIST_OUTLINE_COLOR, None) }
                .context("CreateSolidColorBrush(assist outline)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let loupe_crosshair_brush =
            unsafe { context.CreateSolidColorBrush(&LOUPE_CROSSHAIR_COLOR, None) }
                .context("CreateSolidColorBrush(loupe crosshair)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let loupe_panel_brush = unsafe { context.CreateSolidColorBrush(&LOUPE_PANEL_COLOR, None) }
            .context("CreateSolidColorBrush(loupe panel)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let loupe_border_brush =
            unsafe { context.CreateSolidColorBrush(&LOUPE_BORDER_COLOR, None) }
                .context("CreateSolidColorBrush(loupe border)")?;
        // SAFETY: Same lifetime argument as the dim brush above.
        let loupe_swatch_brush = unsafe { context.CreateSolidColorBrush(&BORDER_COLOR, None) }
            .context("CreateSolidColorBrush(loupe swatch)")?;
        let hint_format = create_text_format(gpu, 16.0, DWRITE_TEXT_ALIGNMENT_CENTER)?;
        let loupe_left_format = create_text_format(gpu, 14.0, DWRITE_TEXT_ALIGNMENT_LEADING)?;
        let annotation_brush = create_annotation_brush(&context)?;
        let annotation_stroke = create_annotation_stroke(gpu.d2d_factory())?;

        Ok(Self {
            swap_chain,
            context,
            target: Some(target),
            frame: None,
            width,
            height,
            dim_brush,
            border_brush,
            border_outline_brush,
            preview_border_brush,
            hint_background_brush,
            assist_outline_brush,
            loupe_panel_brush,
            loupe_crosshair_brush,
            loupe_border_brush,
            loupe_swatch_brush,
            annotation_brush,
            annotation_stroke,
            text_bitmaps: RefCell::new(TextBitmapCache::new()),
            d2d_factory: gpu.d2d_factory().clone(),
            hint_format,
            loupe_left_format,
            hint: HINT_TEXT.to_owned(),
            hint_text: HINT_TEXT.encode_utf16().collect(),
            _thread_affine: PhantomData,
        })
    }

    pub fn width(&self) -> u32 {
        self.width
    }

    pub fn height(&self) -> u32 {
        self.height
    }

    /// Replaces the instruction/status bar text shown at the top of the
    /// overlay. The text is rendered on the next frame.
    /// Updates the hint bar text, skipping re-encoding when unchanged.
    pub fn set_hint(&mut self, text: &str) {
        if self.hint == text {
            return;
        }
        self.hint = text.to_owned();
        self.hint_text = text.encode_utf16().collect();
    }

    /// Uploads a frozen screenshot for this overlay.
    ///
    /// The frame must have exactly the overlay's width and height. The capture
    /// workflow creates one window per monitor and passes that monitor's
    /// physical-pixel frame, so any mismatch indicates a coordinate/DPI bug
    /// and is rejected instead of being stretched silently.
    pub fn set_frame(&mut self, frame: &Bitmap) -> Result<(), RenderError> {
        if frame.width() != self.width || frame.height() != self.height {
            return Err(RenderError::FrameSizeMismatch {
                frame_width: frame.width(),
                frame_height: frame.height(),
                target_width: self.width,
                target_height: self.height,
            });
        }

        let pitch = u32::try_from(frame.stride()).map_err(|_| RenderError::InvalidDimensions {
            width: self.width,
            height: self.height,
        })?;
        let pixel_format = D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_PREMULTIPLIED,
        };
        let properties = D2D1_BITMAP_PROPERTIES1 {
            pixelFormat: pixel_format,
            dpiX: 96.0,
            dpiY: 96.0,
            bitmapOptions: D2D1_BITMAP_OPTIONS_NONE,
            ..Default::default()
        };
        let size = D2D_SIZE_U {
            width: self.width,
            height: self.height,
        };

        // SAFETY: The source buffer is valid for the call; Direct2D copies the
        // pixels into the new bitmap. The dimensions and pitch match the
        // buffer's tightly-packed BGRA8 layout.
        let bitmap = unsafe {
            self.context
                .CreateBitmap(size, Some(frame.data().as_ptr().cast()), pitch, &properties)
        }
        .context("ID2D1DeviceContext::CreateBitmap(frame)")?;

        // SAFETY: ID2D1Bitmap1 is a derived interface of ID2D1Bitmap.
        let base = bitmap
            .cast::<ID2D1Bitmap>()
            .context("ID2D1Bitmap1::cast<ID2D1Bitmap>")?;
        self.frame = Some(base);
        Ok(())
    }

    /// Uploads the frozen frame only when this renderer does not have one yet.
    /// Repaints from selection/draft/cursor changes reuse the GPU bitmap instead
    /// of copying the whole monitor again. A device rebuild creates a fresh
    /// renderer, so that path naturally uploads from the retained CPU frame.
    pub fn ensure_frame(&mut self, frame: &Bitmap) -> Result<(), RenderError> {
        if self.frame.is_some() {
            return Ok(());
        }
        self.set_frame(frame)
    }

    /// Draws the frame, optional committed selection, optional automatic
    /// window preview, and presents it. A committed selection takes precedence
    /// over the preview.
    pub fn render(
        &mut self,
        selection: Option<RectI>,
        preview: Option<RectI>,
    ) -> Result<(), RenderError> {
        self.render_annotated(OverlayScene {
            selection,
            preview,
            annotations: &[],
            draft: None,
            handles: &[],
            selected_outline: None,
            pointer: None,
            toolbar: None,
        })
    }

    /// Draws the same overlay plus committed annotations, an optional
    /// in-progress draft, optional selection/annotation resize handles, an
    /// optional selected-annotation outline in selection-local coordinates,
    /// and an optional pointer assist (crosshair + magnifier) at the cursor.
    /// Annotation geometry and styles are shared with final-image rasterization
    /// so the preview matches copied/saved pixels; handles, outline and pointer
    /// assist are overlay-only visuals and never become part of the output.
    pub fn render_annotated(&mut self, scene: OverlayScene<'_>) -> Result<(), RenderError> {
        self.draw_annotated(scene)?;
        self.present(1)
    }

    /// Draws the overlay without vertical sync (swap chain sync interval 0).
    /// Used only for frame-time diagnostics where `Present(1)` is dominated by
    /// the display refresh rate; normal rendering always uses
    /// [`Self::render_annotated`].
    pub fn render_annotated_uncapped(
        &mut self,
        scene: OverlayScene<'_>,
    ) -> Result<(), RenderError> {
        self.draw_annotated(scene)?;
        self.present(0)
    }

    fn draw_annotated(&mut self, scene: OverlayScene<'_>) -> Result<(), RenderError> {
        let OverlayScene {
            selection,
            preview,
            annotations,
            draft,
            handles,
            selected_outline,
            pointer,
            toolbar,
        } = scene;
        let frame = self.frame.as_ref();
        let canvas = RectI::new(
            0,
            0,
            i32::try_from(self.width).unwrap_or(i32::MAX),
            i32::try_from(self.height).unwrap_or(i32::MAX),
        );
        let selection = selection.and_then(|rect| rect.intersect(&canvas));
        let preview = preview.and_then(|rect| rect.intersect(&canvas));
        let selected_outline = selection.and_then(|selection| {
            selected_outline
                .map(|outline| outline.offset(selection.left, selection.top))
                .and_then(|outline| outline.intersect(&selection))
        });

        let draw_scope = DrawScope::begin(&self.context);
        // SAFETY: The target was set in new(), and every bitmap/brush is owned
        // by this renderer. DrawScope balances BeginDraw/EndDraw on all exits.
        unsafe {
            self.context.Clear(Some(&CLEAR_COLOR));

            if let Some(frame) = frame {
                let destination = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: self.width as f32,
                    bottom: self.height as f32,
                };
                let source = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: self.width as f32,
                    bottom: self.height as f32,
                };
                self.context.DrawBitmap(
                    frame,
                    Some(&destination),
                    1.0,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    Some(&source),
                    None,
                );
            }

            let highlighted = if let Some(selection) = selection {
                Some((selection, &self.border_brush))
            } else {
                preview.map(|preview| (preview, &self.preview_border_brush))
            };

            if let (Some(frame), Some((region, _))) = (frame, highlighted) {
                let full = D2D_RECT_F {
                    left: 0.0,
                    top: 0.0,
                    right: self.width as f32,
                    bottom: self.height as f32,
                };
                self.context.FillRectangle(&full, &self.dim_brush);

                // Redraw the highlighted region without the dim layer. This
                // "dim everything, then reveal the region" approach avoids
                // needing a separate compositor or clip layer.
                let highlighted_rect = selection_to_d2d(region);
                self.context.DrawBitmap(
                    frame,
                    Some(&highlighted_rect),
                    1.0,
                    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                    Some(&highlighted_rect),
                    None,
                );

                if selection.is_some() {
                    draw_annotations(
                        &AnnotationTarget {
                            context: &self.context,
                            factory: &self.d2d_factory,
                            origin: PointI::new(region.left, region.top),
                            clip: region,
                            text_bitmaps: Some(&self.text_bitmaps),
                        },
                        annotations,
                        draft,
                        &self.annotation_brush,
                        &self.annotation_stroke,
                    )?;
                }
            }

            // The crosshair sits under the selection outline and handles so
            // it can never hide the right/bottom border lines it aligns to.
            if let Some(assist) = pointer {
                draw_crosshair(
                    &self.context,
                    assist.position,
                    canvas,
                    &self.border_brush,
                    &self.assist_outline_brush,
                );
            }

            if let Some((region, border_brush)) = highlighted {
                draw_border(
                    &self.context,
                    region,
                    &self.border_outline_brush,
                    border_brush,
                );
                if let Some(outline) = selected_outline {
                    draw_border(
                        &self.context,
                        outline,
                        &self.border_outline_brush,
                        &self.preview_border_brush,
                    );
                }
            }

            if selection.is_some() {
                draw_handles(
                    &self.context,
                    handles,
                    &self.hint_background_brush,
                    &self.border_brush,
                    &self.border_outline_brush,
                );
            }

            // The magnifier is the topmost overlay element so its magnified
            // content is never covered by the outline, handles or crosshair.
            if let (Some(frame), Some(assist)) = (frame, pointer) {
                self.draw_loupe(frame, assist, canvas, selection, toolbar);
            }

            let bar_width = HINT_WIDTH.min((self.width as f32 - 16.0).max(0.0));
            if bar_width > 0.0 && self.height as f32 > HINT_TOP + HINT_HEIGHT {
                let left = (self.width as f32 - bar_width) / 2.0;
                let bar = D2D_RECT_F {
                    left,
                    top: HINT_TOP,
                    right: left + bar_width,
                    bottom: HINT_TOP + HINT_HEIGHT,
                };
                self.context
                    .FillRectangle(&bar, &self.hint_background_brush);
                let text_rect = D2D_RECT_F {
                    left: left + 12.0,
                    top: HINT_TOP + 4.0,
                    right: left + bar_width - 12.0,
                    bottom: HINT_TOP + HINT_HEIGHT - 4.0,
                };
                self.context.DrawText(
                    &self.hint_text,
                    &self.hint_format,
                    &text_rect,
                    &self.border_brush,
                    D2D1_DRAW_TEXT_OPTIONS_NONE,
                    DWRITE_MEASURING_MODE_NATURAL,
                );
            }
        }
        draw_scope.finish()?;
        Ok(())
    }

    fn present(&mut self, sync_interval: u32) -> Result<(), RenderError> {
        // SAFETY: Present is called on the UI thread with a valid swap chain.
        let present = unsafe { self.swap_chain.Present(sync_interval, DXGI_PRESENT(0)) };
        present.ok().context("IDXGISwapChain1::Present")?;
        Ok(())
    }

    /// Recreates the back buffer after the client area size changes.
    pub fn resize(&mut self, width: u32, height: u32) -> Result<(), RenderError> {
        validate_dimensions(width, height)?;
        if width == self.width && height == self.height && self.target.is_some() {
            return Ok(());
        }

        // The D2D target bitmap holds a reference to the back buffer, so it
        // must be detached and dropped before ResizeBuffers.
        // SAFETY: The current target is owned by this renderer.
        unsafe {
            self.context.SetTarget(None);
        }
        self.target = None;
        self.frame = None;

        // SAFETY: All back-buffer references have been released above.
        unsafe {
            self.swap_chain.ResizeBuffers(
                SWAP_CHAIN_BUFFER_COUNT,
                width,
                height,
                DXGI_FORMAT_B8G8R8A8_UNORM,
                DXGI_SWAP_CHAIN_FLAG(0),
            )
        }
        .context("IDXGISwapChain1::ResizeBuffers")?;

        let target = create_target(&self.context, &self.swap_chain)?;
        // SAFETY: Target belongs to this swap chain and context.
        unsafe {
            self.context.SetTarget(&target);
        }

        self.target = Some(target);
        self.width = width;
        self.height = height;
        Ok(())
    }
}

fn create_text_format(
    gpu: &GpuContext,
    size: f32,
    alignment: DWRITE_TEXT_ALIGNMENT,
) -> Result<IDWriteTextFormat, RenderError> {
    let family: Vec<u16> = "Microsoft YaHei UI"
        .encode_utf16()
        .chain(std::iter::once(0))
        .collect();
    let locale: Vec<u16> = "zh-CN".encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: The family and locale strings are NUL-terminated and live for the
    // duration of the call. The DirectWrite factory is owned by this session's
    // GPU context.
    let format = unsafe {
        gpu.dwrite_factory().CreateTextFormat(
            PCWSTR(family.as_ptr()),
            None,
            DWRITE_FONT_WEIGHT_NORMAL,
            DWRITE_FONT_STYLE_NORMAL,
            DWRITE_FONT_STRETCH_NORMAL,
            size,
            PCWSTR(locale.as_ptr()),
        )
    }
    .context("IDWriteFactory::CreateTextFormat")?;

    // SAFETY: The format is a fresh object owned by this renderer.
    unsafe { format.SetTextAlignment(alignment) }.context("IDWriteTextFormat::SetTextAlignment")?;
    // SAFETY: Same fresh object.
    unsafe { format.SetParagraphAlignment(DWRITE_PARAGRAPH_ALIGNMENT_CENTER) }
        .context("IDWriteTextFormat::SetParagraphAlignment")?;
    // SAFETY: Same fresh object.
    unsafe { format.SetWordWrapping(DWRITE_WORD_WRAPPING_NO_WRAP) }
        .context("IDWriteTextFormat::SetWordWrapping")?;
    Ok(format)
}

fn validate_dimensions(width: u32, height: u32) -> Result<(), RenderError> {
    if width == 0 || height == 0 {
        Err(RenderError::InvalidDimensions { width, height })
    } else {
        Ok(())
    }
}

fn create_swap_chain(
    gpu: &GpuContext,
    hwnd: isize,
    width: u32,
    height: u32,
) -> Result<IDXGISwapChain1, RenderError> {
    let description = DXGI_SWAP_CHAIN_DESC1 {
        Width: width,
        Height: height,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        Stereo: false.into(),
        SampleDesc: windows::Win32::Graphics::Dxgi::Common::DXGI_SAMPLE_DESC {
            Count: 1,
            Quality: 0,
        },
        BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
        BufferCount: SWAP_CHAIN_BUFFER_COUNT,
        Scaling: DXGI_SCALING_STRETCH,
        SwapEffect: DXGI_SWAP_EFFECT_FLIP_DISCARD,
        AlphaMode: DXGI_ALPHA_MODE_IGNORE,
        Flags: 0,
    };

    // SAFETY: The GPU device and HWND belong to the UI thread. The swap chain
    // does not reference any single-threaded D2D object at creation time.
    unsafe {
        gpu.dxgi_factory().CreateSwapChainForHwnd(
            gpu.dxgi_device(),
            hwnd_value(hwnd),
            &description,
            None,
            None,
        )
    }
    .context("IDXGIFactory2::CreateSwapChainForHwnd")
}

fn create_target(
    context: &ID2D1DeviceContext,
    swap_chain: &IDXGISwapChain1,
) -> Result<ID2D1Bitmap1, RenderError> {
    // SAFETY: GetBuffer returns the swap chain's current back buffer as an
    // IDXGISurface. It remains owned by the swap chain.
    let surface: IDXGISurface =
        unsafe { swap_chain.GetBuffer(0) }.context("IDXGISwapChain1::GetBuffer")?;

    let properties = D2D1_BITMAP_PROPERTIES1 {
        pixelFormat: D2D1_PIXEL_FORMAT {
            format: DXGI_FORMAT_B8G8R8A8_UNORM,
            alphaMode: D2D1_ALPHA_MODE_IGNORE,
        },
        dpiX: 96.0,
        dpiY: 96.0,
        bitmapOptions: D2D1_BITMAP_OPTIONS_TARGET | D2D1_BITMAP_OPTIONS_CANNOT_DRAW,
        ..Default::default()
    };

    // SAFETY: The surface is a back buffer of this swap chain, and the
    // properties describe a D2D target bitmap.
    unsafe { context.CreateBitmapFromDxgiSurface(&surface, Some(&properties)) }
        .context("ID2D1DeviceContext::CreateBitmapFromDxgiSurface")
}

fn selection_to_d2d(selection: RectI) -> D2D_RECT_F {
    D2D_RECT_F {
        left: selection.left as f32,
        top: selection.top as f32,
        right: selection.right as f32,
        bottom: selection.bottom as f32,
    }
}

fn border_rects(rect: RectI, width: i32) -> [RectI; 4] {
    let border_x = width.max(0).min(rect.width());
    let border_y = width.max(0).min(rect.height());
    [
        RectI::new(rect.left, rect.top, rect.right, rect.top + border_y),
        RectI::new(rect.left, rect.bottom - border_y, rect.right, rect.bottom),
        RectI::new(rect.left, rect.top, rect.left + border_x, rect.bottom),
        RectI::new(rect.right - border_x, rect.top, rect.right, rect.bottom),
    ]
}

fn inset_rect(rect: RectI, inset: i32) -> RectI {
    if inset <= 0 {
        return rect;
    }
    if rect.width() <= inset * 2 || rect.height() <= inset * 2 {
        return RectI::new(rect.left, rect.top, rect.left, rect.top);
    }
    RectI::new(
        rect.left + inset,
        rect.top + inset,
        rect.right - inset,
        rect.bottom - inset,
    )
}

fn selection_border_rects(selection: RectI) -> [RectI; 4] {
    border_rects(selection, SELECTION_BORDER_WIDTH)
}

fn selection_interior(selection: RectI) -> RectI {
    inset_rect(selection, SELECTION_BORDER_WIDTH)
}

fn draw_border(
    context: &ID2D1DeviceContext,
    selection: RectI,
    outline: &ID2D1SolidColorBrush,
    frame: &ID2D1SolidColorBrush,
) {
    for strip in selection_border_rects(selection) {
        fill_strip(context, strip, outline);
    }
    let inner = inset_rect(selection, BORDER_OUTLINE_WIDTH);
    for strip in border_rects(inner, BORDER_WIDTH) {
        fill_strip(context, strip, frame);
    }
}

fn fill_strip(context: &ID2D1DeviceContext, strip: RectI, brush: &ID2D1SolidColorBrush) {
    if strip.is_empty() {
        return;
    }
    let rect = selection_to_d2d(strip);
    // SAFETY: The context is in a BeginDraw/EndDraw block and the brush is
    // owned by the same context.
    unsafe {
        context.FillRectangle(&rect, brush);
    }
}

/// Odd source span that fills the fixed 200-pixel viewport at `zoom` with
/// nearest-neighbor pixels while keeping the target pixel on a whole cell.
fn loupe_sample_span(zoom: f32) -> i32 {
    let zoom = zoom.clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM);
    let needed = (LOUPE_CONTENT_SIZE as f32 / zoom).ceil() as i32;
    if needed % 2 == 0 { needed + 1 } else { needed }
}

/// Floating-point rectangle used for the magnifier's subpixel destination and
/// markers under continuous zoom.
#[derive(Clone, Copy, Debug, PartialEq)]
struct RectF {
    left: f32,
    top: f32,
    right: f32,
    bottom: f32,
}

impl RectF {
    fn new(left: f32, top: f32, right: f32, bottom: f32) -> Self {
        Self {
            left,
            top,
            right,
            bottom,
        }
    }

    fn from_rect(rect: RectI) -> Self {
        Self {
            left: rect.left as f32,
            top: rect.top as f32,
            right: rect.right as f32,
            bottom: rect.bottom as f32,
        }
    }

    #[cfg(test)]
    fn width(self) -> f32 {
        self.right - self.left
    }

    #[cfg(test)]
    fn height(self) -> f32 {
        self.bottom - self.top
    }

    fn intersect(self, other: Self) -> Option<Self> {
        let left = self.left.max(other.left);
        let top = self.top.max(other.top);
        let right = self.right.min(other.right);
        let bottom = self.bottom.min(other.bottom);
        if right <= left || bottom <= top {
            None
        } else {
            Some(Self::new(left, top, right, bottom))
        }
    }

    fn to_d2d(self) -> D2D_RECT_F {
        D2D_RECT_F {
            left: self.left,
            top: self.top,
            right: self.right,
            bottom: self.bottom,
        }
    }
}

fn loupe_box_width() -> i32 {
    LOUPE_CONTENT_SIZE + 2 * LOUPE_FRAME_WIDTH
}

fn loupe_box_height() -> i32 {
    LOUPE_CONTENT_SIZE + 2 * LOUPE_FRAME_WIDTH + LOUPE_INFO_HEIGHT
}

/// The rectangles making up the magnifier box: the fixed framed viewport,
/// the readout bar below it and the full outer box.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoupeRects {
    box_rect: RectI,
    content: RectI,
    info: RectI,
}

/// Left-aligned readout geometry inside the loupe info bar: both rows share
/// the same left margin so the coordinate row and the swatch/color row line
/// up instead of one being centered and the other left-biased (ADR-0062).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LoupeReadoutRects {
    swatch: RectI,
    coord: RectI,
    color: RectI,
}

fn loupe_readout_rects(info: RectI) -> LoupeReadoutRects {
    let half = LOUPE_INFO_HEIGHT / 2;
    let left = info.left + LOUPE_INFO_TEXT_MARGIN;
    let right = (info.right - LOUPE_INFO_TEXT_MARGIN).max(left);
    let swatch_top = info.top + half + (half - LOUPE_SWATCH_SIZE).max(0) / 2;
    let swatch = RectI::new(
        left,
        swatch_top,
        left + LOUPE_SWATCH_SIZE,
        swatch_top + LOUPE_SWATCH_SIZE,
    );
    let color_left = (swatch.right + LOUPE_SWATCH_GAP).min(right);
    LoupeReadoutRects {
        swatch,
        coord: RectI::new(left, info.top, right, info.top + half),
        color: RectI::new(color_left, info.top + half, right, info.bottom),
    }
}

fn loupe_rects(box_rect: RectI) -> LoupeRects {
    let content = RectI::new(
        box_rect.left + LOUPE_FRAME_WIDTH,
        box_rect.top + LOUPE_FRAME_WIDTH,
        box_rect.left + LOUPE_FRAME_WIDTH + LOUPE_CONTENT_SIZE,
        box_rect.top + LOUPE_FRAME_WIDTH + LOUPE_CONTENT_SIZE,
    );
    let info = RectI::new(
        box_rect.left + LOUPE_OUTLINE_WIDTH,
        content.bottom + LOUPE_BORDER_WIDTH,
        box_rect.right - LOUPE_OUTLINE_WIDTH,
        box_rect.bottom - LOUPE_OUTLINE_WIDTH,
    );
    LoupeRects {
        box_rect,
        content,
        info,
    }
}

/// Area where `candidate` overlaps the selection border (the frame that
/// `draw_border` paints). A candidate fully outside the selection or fully
/// inside its interior leaves the border visible and scores zero.
fn selection_boundary_overlap(candidate: RectI, selection: RectI) -> i64 {
    let Some(hit) = candidate.intersect(&selection) else {
        return 0;
    };
    let interior = selection_interior(selection);
    let inner_hit = if interior.is_empty() {
        0
    } else {
        candidate
            .intersect(&interior)
            .map(|rect| i64::from(rect.width()) * i64::from(rect.height()))
            .unwrap_or(0)
    };
    i64::from(hit.width()) * i64::from(hit.height()) - inner_hit
}

fn inside_selection_interior(candidate: RectI, selection: RectI) -> bool {
    let interior = selection_interior(selection);
    !interior.is_empty() && candidate.intersect(&interior) == Some(candidate)
}

/// Computes the magnifier source, destination and box rectangles.
///
/// The magnifier box and its 200×200 content viewport stay fixed. The zoom
/// changes the magnification inside that viewport: an odd source span around
/// the viewport center is scaled and center-cropped to fill the viewport, so
/// the targeted endpoint pixel always occupies a whole, centered cell when
/// the content offset is zero. The content offset pans the sampled center in
/// source pixels while keeping the target cell visible. Near screen edges the
/// source is clipped to `canvas` and the destination shifts by the same
/// amount, keeping the endpoint pixel's true position visible.
///
/// Placement considers four corners around the pixel, clamped to the canvas,
/// plus interior corners when the selection can fully contain the box.
/// Candidates are ranked by: never covering the selection border, avoiding
/// the toolbar, preferring a position outside the selection, and finally the
/// smallest drift from the ideal corner. When screen edges make every
/// outside position cross the border, the box moves fully inside the
/// selection instead of hiding the boundary the magnifier exists to align.
fn loupe_layout(
    cursor: PointI,
    canvas: RectI,
    selection: Option<RectI>,
    toolbar: Option<RectI>,
    zoom: f32,
    offset: PointI,
) -> (RectI, RectF, LoupeRects) {
    let zoom = zoom.clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM);
    let offset = clamp_loupe_offset(offset, zoom);
    let box_width = loupe_box_width();
    let box_height = loupe_box_height();
    let placement = LOUPE_PLACEMENT_OFFSET;
    let clamp = |bounds: RectI, mut left: i32, mut top: i32| {
        left = left.clamp(bounds.left, (bounds.right - box_width).max(bounds.left));
        top = top.clamp(bounds.top, (bounds.bottom - box_height).max(bounds.top));
        RectI::new(left, top, left + box_width, top + box_height)
    };
    let overlap_area = |rect: &RectI, avoid: Option<RectI>| {
        avoid
            .and_then(|avoid| rect.intersect(&avoid))
            .map(|hit| i64::from(hit.width()) * i64::from(hit.height()))
            .unwrap_or(0)
    };
    let ideals = [
        (cursor.x + placement, cursor.y + placement),
        (cursor.x - placement - box_width, cursor.y + placement),
        (cursor.x + placement, cursor.y - placement - box_height),
        (
            cursor.x - placement - box_width,
            cursor.y - placement - box_height,
        ),
    ];
    let candidates_for = |bounds: RectI| -> Vec<(RectI, i64)> {
        ideals
            .iter()
            .map(|(left, top)| {
                let box_rect = clamp(bounds, *left, *top);
                let drift = i64::from((box_rect.left - *left).abs())
                    + i64::from((box_rect.top - *top).abs());
                (box_rect, drift)
            })
            .collect()
    };
    let mut candidates = candidates_for(canvas);
    if let Some(selection) = selection {
        let interior = selection_interior(selection);
        if interior.width() >= box_width && interior.height() >= box_height {
            candidates.extend(candidates_for(interior));
        }
    }
    let box_rect = candidates
        .iter()
        .min_by_key(|(rect, drift)| {
            let boundary =
                selection.map_or(0, |selection| selection_boundary_overlap(*rect, selection));
            let toolbar_overlap = overlap_area(rect, toolbar);
            let inside =
                selection.is_some_and(|selection| inside_selection_interior(*rect, selection));
            (boundary, toolbar_overlap, inside, *drift)
        })
        .map(|(rect, _)| *rect)
        .unwrap_or_else(|| clamp(canvas, cursor.x + placement, cursor.y + placement));

    let rects = loupe_rects(box_rect);
    let span = loupe_sample_span(zoom);
    let half = span / 2;
    let center = PointI::new(cursor.x + offset.x, cursor.y + offset.y);
    let raw = RectI::new(
        center.x - half,
        center.y - half,
        center.x - half + span,
        center.y - half + span,
    );
    let src = raw.intersect(&canvas).unwrap_or(raw);
    // Odd span × fractional zoom can exceed the fixed viewport; center-crop
    // it so the target cell stays centered.
    let crop = (span as f32 * zoom - LOUPE_CONTENT_SIZE as f32) / 2.0;
    let full_left = rects.content.left as f32 - crop;
    let full_top = rects.content.top as f32 - crop;
    let destination = RectF::new(
        full_left + (src.left - raw.left) as f32 * zoom,
        full_top + (src.top - raw.top) as f32 * zoom,
        full_left + (src.right - raw.left) as f32 * zoom,
        full_top + (src.bottom - raw.top) as f32 * zoom,
    );
    (src, destination, rects)
}

/// Magnified strips of the selection outline that fall inside the sample
/// window. The strips sit just outside the selected pixels, so the crop
/// boundary is visible at its exact magnified position without hiding any
/// pixel that belongs to the screenshot.
fn loupe_selection_border_rects(
    src: RectI,
    destination: RectF,
    selection: Option<RectI>,
    zoom: f32,
    content: RectI,
) -> Vec<RectF> {
    let zoom = zoom.clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM);
    let Some(selection) = selection else {
        return Vec::new();
    };
    let width = BORDER_WIDTH;
    let strips = [
        RectI::new(
            selection.left - width,
            selection.top - width,
            selection.right + width,
            selection.top,
        ),
        RectI::new(
            selection.left - width,
            selection.bottom,
            selection.right + width,
            selection.bottom + width,
        ),
        RectI::new(
            selection.left - width,
            selection.top,
            selection.left,
            selection.bottom,
        ),
        RectI::new(
            selection.right,
            selection.top,
            selection.right + width,
            selection.bottom,
        ),
    ];
    let content = RectF::from_rect(content);
    strips
        .into_iter()
        .filter_map(|strip| {
            let clipped = strip.intersect(&src)?;
            let mapped = RectF::new(
                destination.left + (clipped.left - src.left) as f32 * zoom,
                destination.top + (clipped.top - src.top) as f32 * zoom,
                destination.left + (clipped.right - src.left) as f32 * zoom,
                destination.top + (clipped.bottom - src.top) as f32 * zoom,
            );
            mapped.intersect(content)
        })
        .collect()
}

/// Draws the crosshair at the cursor (dark backing, light core). It is drawn
/// beneath the selection outline so the border lines stay visible.
fn draw_crosshair(
    context: &ID2D1DeviceContext,
    cursor: PointI,
    canvas: RectI,
    core: &ID2D1SolidColorBrush,
    backing: &ID2D1SolidColorBrush,
) {
    let strips = [
        RectI::new(cursor.x - 1, canvas.top, cursor.x + 1, canvas.bottom),
        RectI::new(canvas.left, cursor.y - 1, canvas.right, cursor.y + 1),
    ];
    for strip in strips {
        let rect = selection_to_d2d(strip);
        // SAFETY: Inside BeginDraw/EndDraw; brushes are owned by the renderer.
        unsafe {
            context.FillRectangle(&rect, backing);
        }
    }
    let cores = [
        RectI::new(cursor.x, canvas.top, cursor.x + 1, canvas.bottom),
        RectI::new(canvas.left, cursor.y, canvas.right, cursor.y + 1),
    ];
    for core_strip in cores {
        let rect = selection_to_d2d(core_strip);
        // SAFETY: Same as above.
        unsafe {
            context.FillRectangle(&rect, core);
        }
    }
}

/// The magnified cell of the targeted endpoint pixel, shifted by the content
/// pan offset while clamped to remain inside the fixed viewport.
fn loupe_center_cell(content: RectI, zoom: f32, offset: PointI) -> RectF {
    let zoom = zoom.clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM);
    let offset = clamp_loupe_offset(offset, zoom);
    let left =
        content.left as f32 + (LOUPE_CONTENT_SIZE as f32 - zoom) / 2.0 - offset.x as f32 * zoom;
    let top =
        content.top as f32 + (LOUPE_CONTENT_SIZE as f32 - zoom) / 2.0 - offset.y as f32 * zoom;
    RectF::new(left, top, left + zoom, top + zoom)
}

/// Four crosshair arms, each one magnified cell wide and hugging the outside
/// of the target pixel cell (Snipaste-style), extending to the viewport edges.
fn loupe_crosshair_rects(content: RectI, zoom: f32, offset: PointI) -> [RectF; 4] {
    let cell = loupe_center_cell(content, zoom, offset);
    [
        RectF::new(cell.left, content.top as f32, cell.right, cell.top),
        RectF::new(cell.left, cell.bottom, cell.right, content.bottom as f32),
        RectF::new(content.left as f32, cell.top, cell.left, cell.bottom),
        RectF::new(cell.right, cell.top, content.right as f32, cell.bottom),
    ]
}

impl OverlayRenderer {
    /// Draws the magnifier loupe sampling the frozen frame (never the live
    /// screen) at the targeted endpoint pixel: raw magnified pixels, the
    /// selection boundary magnified in place, the center-cell crosshair arms
    /// and the coordinate/color readout bar.
    fn draw_loupe(
        &self,
        frame: &ID2D1Bitmap,
        assist: PointerAssist,
        canvas: RectI,
        selection: Option<RectI>,
        toolbar: Option<RectI>,
    ) {
        let zoom = assist.zoom.clamp(LOUPE_MIN_ZOOM, LOUPE_MAX_ZOOM);
        let (src, destination, rects) = loupe_layout(
            assist.position,
            canvas,
            selection,
            toolbar,
            zoom,
            assist.offset,
        );
        let box_rect = rects.box_rect;
        let content = rects.content;
        let info = rects.info;
        let outer = selection_to_d2d(box_rect);
        let frame_area = selection_to_d2d(RectI::new(
            box_rect.left + LOUPE_OUTLINE_WIDTH,
            box_rect.top + LOUPE_OUTLINE_WIDTH,
            box_rect.right - LOUPE_OUTLINE_WIDTH,
            content.bottom + LOUPE_BORDER_WIDTH,
        ));
        let content_rect = selection_to_d2d(content);
        let destination_rect = destination.to_d2d();
        let source_rect = selection_to_d2d(src);
        // SAFETY: Inside the outer BeginDraw/EndDraw block; the frame and
        // brushes belong to this renderer and the context. The clip balances
        // with PopAxisAlignedClip immediately after the bitmap draw.
        unsafe {
            self.context.FillRectangle(&outer, &self.loupe_panel_brush);
            self.context.FillRectangle(&frame_area, &self.border_brush);
            self.context
                .FillRectangle(&content_rect, &self.loupe_panel_brush);
            self.context
                .PushAxisAlignedClip(&content_rect, D2D1_ANTIALIAS_MODE_ALIASED);
            self.context.DrawBitmap(
                frame,
                Some(&destination_rect),
                1.0,
                D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
                Some(&source_rect),
                None,
            );
            self.context.PopAxisAlignedClip();
        }

        // The endpoint pixel cell stays fully visible: the translucent
        // crosshair arms are as wide as that cell and start just outside it,
        // while the opaque selection outline sits outside the selected pixels.
        for strip in loupe_crosshair_rects(content, zoom, assist.offset) {
            let rect = strip.to_d2d();
            // SAFETY: Same as above.
            unsafe {
                self.context
                    .FillRectangle(&rect, &self.loupe_crosshair_brush);
            }
        }
        for strip in loupe_selection_border_rects(src, destination, selection, zoom, content) {
            let rect = strip.to_d2d();
            // SAFETY: Same as above.
            unsafe {
                self.context.FillRectangle(&rect, &self.loupe_border_brush);
            }
        }

        // Readout bar: desktop pixel coordinates on the first line, color
        // swatch and value on the second.
        let coord_text = format!(
            "({}, {})",
            assist.screen_position.x, assist.screen_position.y
        );
        let coord_units: Vec<u16> = coord_text.encode_utf16().collect();
        let color = assist.color;
        let color_value = assist.color_format.format(color);
        let color_units: Vec<u16> = color_value.encode_utf16().collect();
        let readout = loupe_readout_rects(info);
        let swatch = selection_to_d2d(readout.swatch);
        let swatch_inner_rect = RectI::new(
            readout.swatch.left + 1,
            readout.swatch.top + 1,
            readout.swatch.right - 1,
            readout.swatch.bottom - 1,
        );
        let swatch_inner = selection_to_d2d(swatch_inner_rect);
        let swatch_color = D2D1_COLOR_F {
            r: f32::from(color[0]) / 255.0,
            g: f32::from(color[1]) / 255.0,
            b: f32::from(color[2]) / 255.0,
            a: 1.0,
        };
        // SAFETY: The swatch brush belongs to this context.
        unsafe {
            self.loupe_swatch_brush.SetColor(&swatch_color);
            self.context.FillRectangle(&swatch, &self.border_brush);
            self.context
                .FillRectangle(&swatch_inner, &self.loupe_swatch_brush);
        }
        let coord_rect = selection_to_d2d(readout.coord);
        let color_rect = selection_to_d2d(readout.color);
        // SAFETY: The text buffers are alive for the call; formats and brushes
        // belong to this renderer.
        unsafe {
            self.context.DrawText(
                &coord_units,
                &self.loupe_left_format,
                &coord_rect,
                &self.border_brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
            self.context.DrawText(
                &color_units,
                &self.loupe_left_format,
                &color_rect,
                &self.border_brush,
                D2D1_DRAW_TEXT_OPTIONS_NONE,
                DWRITE_MEASURING_MODE_NATURAL,
            );
        }
    }
}

fn draw_handles(
    context: &ID2D1DeviceContext,
    handles: &[RectI],
    fill: &ID2D1SolidColorBrush,
    frame: &ID2D1SolidColorBrush,
    outline: &ID2D1SolidColorBrush,
) {
    for handle in handles {
        if handle.is_empty() {
            continue;
        }
        // A 1px dark outline, 1px white ring and dark center stay legible on
        // white, dark and colored content alike.
        for strip in border_rects(*handle, BORDER_OUTLINE_WIDTH) {
            fill_strip(context, strip, outline);
        }
        let frame_rect = inset_rect(*handle, BORDER_OUTLINE_WIDTH);
        for strip in border_rects(frame_rect, BORDER_OUTLINE_WIDTH.min(BORDER_WIDTH)) {
            fill_strip(context, strip, frame);
        }
        let inner_rect = inset_rect(*handle, BORDER_OUTLINE_WIDTH + 1);
        if !inner_rect.is_empty() {
            let rect = selection_to_d2d(inner_rect);
            // SAFETY: The context is in a BeginDraw/EndDraw block and the
            // brush is owned by the same context.
            unsafe {
                context.FillRectangle(&rect, fill);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_zero_sized_targets() {
        assert!(matches!(
            validate_dimensions(0, 1),
            Err(RenderError::InvalidDimensions { .. })
        ));
        assert!(matches!(
            validate_dimensions(1, 0),
            Err(RenderError::InvalidDimensions { .. })
        ));
    }

    #[test]
    fn clamps_selection_to_canvas() {
        let canvas = RectI::new(0, 0, 100, 100);
        let selection = RectI::new(-10, 50, 150, 120);
        assert_eq!(
            selection.intersect(&canvas),
            Some(RectI::new(0, 50, 100, 100))
        );
    }

    #[test]
    fn selection_border_reserves_dark_outline_and_white_frame() {
        let selection = RectI::new(10, 20, 110, 120);
        let strips = selection_border_rects(selection);
        assert_eq!(strips[0], RectI::new(10, 20, 110, 23));
        assert_eq!(strips[1], RectI::new(10, 117, 110, 120));
        assert_eq!(strips[2], RectI::new(10, 20, 13, 120));
        assert_eq!(strips[3], RectI::new(107, 20, 110, 120));
        assert_eq!(selection_interior(selection), RectI::new(13, 23, 107, 117));
        // Selections smaller than the frame use the whole area for the outer
        // outline and leave no interior for the loupe to fall back into.
        let tiny = RectI::new(5, 5, 7, 7);
        assert!(selection_interior(tiny).is_empty());
        assert!(inset_rect(tiny, 1).is_empty());
        // The loupe's projected crop marker keeps its 2-source-pixel width.
        assert_eq!(BORDER_WIDTH, 2);
    }

    #[test]
    fn loupe_zoom_normalizes_and_steps_through_levels() {
        assert_eq!(normalize_loupe_zoom(-4), 2);
        assert_eq!(normalize_loupe_zoom(8), 8);
        assert_eq!(normalize_loupe_zoom(15), 16);
        assert_eq!(normalize_loupe_zoom(99), 32);
        assert_eq!(stepped_loupe_zoom(LOUPE_DEFAULT_ZOOM, 1), 10);
        assert_eq!(stepped_loupe_zoom(LOUPE_DEFAULT_ZOOM, -1), 6);
        assert_eq!(stepped_loupe_zoom(8, 2), 12);
        assert_eq!(stepped_loupe_zoom(16, 1), 20);
        assert_eq!(stepped_loupe_zoom(6, -1), 4);
        assert_eq!(stepped_loupe_zoom(2, -1), 2);
        assert_eq!(stepped_loupe_zoom(32, 1), 32);
        // Wheel zoom is continuous and clamps instead of snapping to presets.
        assert!((continuous_loupe_zoom(8.0, 1) - 9.6).abs() < 1e-4);
        assert!((continuous_loupe_zoom(8.0, -1) - 8.0 / 1.2).abs() < 1e-4);
        assert_eq!(continuous_loupe_zoom(100.0, 1), LOUPE_MAX_ZOOM);
        assert_eq!(continuous_loupe_zoom(0.1, -1), LOUPE_MIN_ZOOM);
        assert_eq!(continuous_loupe_zoom(9.6, 0), 9.6);
    }

    #[test]
    fn loupe_zoom_changes_content_magnification_not_box_size() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let zero = PointI::new(0, 0);
        let expected_spans = [
            (2.0, 101),
            (4.0, 51),
            (6.0, 35),
            (8.0, 25),
            (10.0, 21),
            (12.0, 17),
            (16.0, 13),
            (20.0, 11),
            (24.0, 9),
            (32.0, 7),
        ];
        for (zoom, span) in expected_spans {
            assert_eq!(loupe_sample_span(zoom), span);
            let (src, dest, rects) =
                loupe_layout(PointI::new(800, 600), canvas, None, None, zoom, zero);
            assert_eq!(rects.content.width(), LOUPE_CONTENT_SIZE);
            assert_eq!(rects.content.height(), LOUPE_CONTENT_SIZE);
            assert_eq!(rects.box_rect.width(), 206);
            assert_eq!(rects.box_rect.height(), 250);
            assert_eq!(rects.info.height(), LOUPE_INFO_HEIGHT);
            assert_eq!(
                src,
                RectI::new(
                    800 - span / 2,
                    600 - span / 2,
                    800 - span / 2 + span,
                    600 - span / 2 + span
                )
            );
            let crop = (span as f32 * zoom - LOUPE_CONTENT_SIZE as f32) / 2.0;
            let content = RectF::from_rect(rects.content);
            assert_eq!(
                dest,
                RectF::new(
                    content.left - crop,
                    content.top - crop,
                    content.left - crop + span as f32 * zoom,
                    content.top - crop + span as f32 * zoom
                )
            );

            let cell = loupe_center_cell(rects.content, zoom, zero);
            assert_eq!(cell.width(), zoom);
            assert_eq!(cell.height(), zoom);
            let mapped_cell = RectF::new(
                dest.left + (800 - src.left) as f32 * zoom,
                dest.top + (600 - src.top) as f32 * zoom,
                dest.left + (801 - src.left) as f32 * zoom,
                dest.top + (601 - src.top) as f32 * zoom,
            );
            assert_eq!(cell, mapped_cell);
            assert_eq!(
                cell.left + cell.right,
                2.0 * (content.left + LOUPE_CONTENT_SIZE as f32 / 2.0)
            );
            assert_eq!(
                cell.top + cell.bottom,
                2.0 * (content.top + LOUPE_CONTENT_SIZE as f32 / 2.0)
            );
            assert!(cell.left >= content.left && cell.right <= content.right);
            assert!(cell.top >= content.top && cell.bottom <= content.bottom);
            for arm in loupe_crosshair_rects(rects.content, zoom, zero) {
                assert!(arm.intersect(cell).is_none());
                assert!(arm.intersect(content).is_some());
            }
        }
    }

    #[test]
    fn loupe_offset_pans_content_and_clamps_to_keep_target_visible() {
        assert_eq!(loupe_offset_limit(6.0), 16);
        assert_eq!(loupe_offset_limit(8.0), 11);
        assert_eq!(loupe_offset_limit(10.0), 9);
        assert_eq!(loupe_offset_limit(12.0), 7);
        assert_eq!(loupe_offset_limit(16.0), 5);

        let zero = PointI::new(0, 0);
        assert_eq!(stepped_loupe_offset(zero, 1, 0, 8.0), PointI::new(1, 0));
        assert_eq!(stepped_loupe_offset(zero, 0, -1, 8.0), PointI::new(0, -1));
        assert_eq!(
            stepped_loupe_offset(PointI::new(11, 0), 1, 0, 8.0),
            PointI::new(11, 0)
        );
        assert_eq!(
            stepped_loupe_offset(PointI::new(-11, 0), -1, 0, 8.0),
            PointI::new(-11, 0)
        );
        assert_eq!(
            stepped_loupe_offset(PointI::new(11, -11), 50, -50, 8.0),
            PointI::new(11, -11)
        );
        // Narrowing the visible range when zooming in clamps the offset.
        assert_eq!(
            stepped_loupe_offset(PointI::new(11, -11), 0, 0, 16.0),
            PointI::new(5, -5)
        );

        let canvas = RectI::new(0, 0, 1920, 1080);
        let cursor = PointI::new(600, 500);
        let zoom = LOUPE_DEFAULT_ZOOM as f32;
        let (src_base, dest_base, rects_base) =
            loupe_layout(cursor, canvas, None, None, zoom, zero);
        let pan = PointI::new(3, -2);
        let (src_pan, dest_pan, rects_pan) = loupe_layout(cursor, canvas, None, None, zoom, pan);

        // The box and viewport stay put; only sampled content and markers move.
        assert_eq!(rects_base.box_rect, rects_pan.box_rect);
        assert_eq!(rects_base.content, rects_pan.content);
        assert_eq!(dest_base, dest_pan);
        assert_eq!(src_pan, src_base.offset(pan.x, pan.y));
        let cell_base = loupe_center_cell(rects_base.content, zoom, zero);
        let cell_pan = loupe_center_cell(rects_pan.content, zoom, pan);
        assert_eq!(cell_pan.left - cell_base.left, -pan.x as f32 * zoom);
        assert_eq!(cell_pan.top - cell_base.top, -pan.y as f32 * zoom);

        // At every zoom each corner of the pan range keeps the target cell
        // fully inside the fixed viewport with room for the crosshair arms.
        for zoom in LOUPE_ZOOM_LEVELS {
            let zoom = zoom as f32;
            let limit = loupe_offset_limit(zoom);
            for offset in [
                PointI::new(limit, limit),
                PointI::new(-limit, -limit),
                PointI::new(limit, -limit),
                PointI::new(-limit, limit),
            ] {
                let (_, _, rects) = loupe_layout(cursor, canvas, None, None, zoom, offset);
                let cell = loupe_center_cell(rects.content, zoom, offset);
                let content = RectF::from_rect(rects.content);
                assert!(
                    cell.left > content.left && cell.right < content.right,
                    "cell {cell:?} escaped viewport {content:?} at zoom {zoom} offset {offset:?}",
                );
                assert!(
                    cell.top > content.top && cell.bottom < content.bottom,
                    "cell {cell:?} escaped viewport {content:?} at zoom {zoom} offset {offset:?}",
                );
                for arm in loupe_crosshair_rects(rects.content, zoom, offset) {
                    assert!(arm.intersect(cell).is_none());
                    assert!(arm.intersect(content).is_some());
                }
            }
        }
    }

    #[test]
    fn loupe_centers_the_cursor_pixel_and_flips_near_edges() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let zoom = LOUPE_DEFAULT_ZOOM as f32;
        let offset = PointI::new(0, 0);
        let placement = LOUPE_PLACEMENT_OFFSET;
        let box_width = loupe_box_width();
        let box_height = loupe_box_height();

        // Middle of the screen: full 25x25 source window, box at cursor +
        // placement offset, destination exactly fills the viewport.
        let (src, dest, rects) =
            loupe_layout(PointI::new(500, 500), canvas, None, None, zoom, offset);
        assert_eq!(src, RectI::new(488, 488, 513, 513));
        assert_eq!(
            rects.box_rect,
            RectI::new(520, 520, 520 + box_width, 520 + box_height)
        );
        assert_eq!(
            rects.content,
            RectI::new(
                520 + LOUPE_FRAME_WIDTH,
                520 + LOUPE_FRAME_WIDTH,
                520 + LOUPE_FRAME_WIDTH + LOUPE_CONTENT_SIZE,
                520 + LOUPE_FRAME_WIDTH + LOUPE_CONTENT_SIZE
            )
        );
        assert_eq!(dest, RectF::from_rect(rects.content));
        assert_eq!(rects.info.left, rects.box_rect.left + LOUPE_OUTLINE_WIDTH);
        assert_eq!(rects.info.right, rects.box_rect.right - LOUPE_OUTLINE_WIDTH);
        assert_eq!(rects.info.top, rects.content.bottom + LOUPE_BORDER_WIDTH);
        assert_eq!(rects.info.height(), LOUPE_INFO_HEIGHT);

        // Bottom-right corner: the box flips to the top-left of the cursor.
        let (_, _, rects) = loupe_layout(PointI::new(1910, 1070), canvas, None, None, zoom, offset);
        assert_eq!(
            rects.box_rect,
            RectI::new(
                1910 - placement - box_width,
                1070 - placement - box_height,
                1910 - placement,
                1070 - placement
            )
        );

        // Left edge: the source clips at the canvas and the destination
        // shifts by the clipped amount, keeping the cursor pixel's position.
        let (src, dest, rects) =
            loupe_layout(PointI::new(3, 500), canvas, None, None, zoom, offset);
        assert_eq!(src, RectI::new(0, 488, 16, 513));
        assert_eq!(dest.left, rects.content.left as f32 + 9.0 * zoom);
        assert_eq!(dest.top, rects.content.top as f32);
    }

    #[test]
    fn loupe_moves_outside_the_selection_for_top_left_anchors() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let selection = RectI::new(300, 300, 900, 900);
        let zero = PointI::new(0, 0);

        // Anchors on the top-left corner, the top edge and the left edge all
        // place the loupe outside the selection instead of covering it.
        for cursor in [
            PointI::new(300, 300),
            PointI::new(600, 300),
            PointI::new(300, 600),
        ] {
            let (_, _, rects) = loupe_layout(
                cursor,
                canvas,
                Some(selection),
                None,
                LOUPE_DEFAULT_ZOOM as f32,
                zero,
            );
            assert!(
                rects.box_rect.intersect(&selection).is_none(),
                "loupe at {cursor:?} overlaps the selection: {:?}",
                rects.box_rect
            );
        }
    }

    #[test]
    fn loupe_falls_back_inside_selection_when_edges_leave_no_outside_room() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let zero = PointI::new(0, 0);
        let cases = [
            (RectI::new(0, 0, 700, 600), PointI::new(0, 0)),
            (RectI::new(0, 600, 1920, 1080), PointI::new(1919, 1079)),
            (RectI::new(1220, 0, 1920, 600), PointI::new(1919, 0)),
        ];

        for (selection, cursor) in cases {
            let (_, _, rects) = loupe_layout(
                cursor,
                canvas,
                Some(selection),
                None,
                LOUPE_DEFAULT_ZOOM as f32,
                zero,
            );
            assert!(
                inside_selection_interior(rects.box_rect, selection),
                "loupe at {cursor:?} did not move inside selection {selection:?}: {:?}",
                rects.box_rect
            );
            for strip in selection_border_rects(selection) {
                assert!(
                    rects.box_rect.intersect(&strip).is_none(),
                    "loupe at {cursor:?} covers selection border {strip:?}: {:?}",
                    rects.box_rect
                );
            }
        }
    }

    #[test]
    fn loupe_avoids_the_toolbar() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let toolbar = RectI::new(0, 900, 1920, 1080);
        let cursor = PointI::new(500, 880);
        let (_, _, rects) = loupe_layout(
            cursor,
            canvas,
            None,
            Some(toolbar),
            LOUPE_DEFAULT_ZOOM as f32,
            PointI::new(0, 0),
        );
        assert!(rects.box_rect.intersect(&toolbar).is_none());
    }

    #[test]
    fn loupe_selection_border_marks_the_exact_crop_boundary() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let selection = RectI::new(500, 480, 510, 600);
        let zoom = LOUPE_DEFAULT_ZOOM as f32;
        let (src, dest, rects) = loupe_layout(
            PointI::new(505, 500),
            canvas,
            Some(selection),
            None,
            zoom,
            PointI::new(0, 0),
        );
        let content = rects.content;
        let strips = loupe_selection_border_rects(src, dest, Some(selection), zoom, content);

        // Both vertical selection edges fall inside the source window, so
        // the left and right strips are drawn; the horizontal edges are
        // outside it and contribute no strips.
        assert_eq!(strips.len(), 2);
        assert_eq!(
            strips[0],
            RectF::new(
                dest.left + (498 - src.left) as f32 * zoom,
                dest.top,
                dest.left + (498 - src.left + 2) as f32 * zoom,
                dest.bottom
            )
        );
        assert_eq!(
            strips[1],
            RectF::new(
                dest.left + (510 - src.left) as f32 * zoom,
                dest.top,
                dest.left + (512 - src.left) as f32 * zoom,
                dest.bottom
            )
        );

        assert!(loupe_selection_border_rects(src, dest, None, zoom, content).is_empty());
        let covering = RectI::new(0, 0, 1920, 1080);
        assert!(loupe_selection_border_rects(src, dest, Some(covering), zoom, content).is_empty());

        // A small selection inside the sample window shows all four edges,
        // each immediately outside the selected pixel cells.
        let small = RectI::new(504, 499, 507, 502);
        let strips = loupe_selection_border_rects(src, dest, Some(small), zoom, content);
        assert_eq!(strips.len(), 4);
        let selected_dest = RectF::new(
            dest.left + (small.left - src.left) as f32 * zoom,
            dest.top + (small.top - src.top) as f32 * zoom,
            dest.left + (small.right - src.left) as f32 * zoom,
            dest.top + (small.bottom - src.top) as f32 * zoom,
        );
        for strip in strips {
            assert!(
                strip.intersect(selected_dest).is_none(),
                "selection border covers selected pixels: {strip:?}"
            );
        }

        // Panning the content clips the magnified selection strips to the
        // fixed viewport instead of spilling over the loupe border.
        let pan = PointI::new(loupe_offset_limit(zoom), loupe_offset_limit(zoom));
        let (src, dest, rects) = loupe_layout(
            PointI::new(505, 500),
            canvas,
            Some(selection),
            None,
            zoom,
            pan,
        );
        let content = RectF::from_rect(rects.content);
        for strip in loupe_selection_border_rects(src, dest, Some(selection), zoom, rects.content) {
            assert!(strip.intersect(content).is_some());
            assert!(
                strip.left >= content.left
                    && strip.right <= content.right
                    && strip.top >= content.top
                    && strip.bottom <= content.bottom
            );
        }
    }

    #[test]
    fn loupe_crosshair_arms_hug_the_outside_of_the_center_cell() {
        let content = RectI::new(523, 523, 723, 723);
        let zoom = LOUPE_DEFAULT_ZOOM as f32;
        let offset = PointI::new(0, 0);
        let cell = loupe_center_cell(content, zoom, offset);
        let arms = loupe_crosshair_rects(content, zoom, offset);

        assert_eq!(cell, RectF::new(619.0, 619.0, 627.0, 627.0));

        // Each arm is one magnified cell wide and flush with the cell edges.
        assert_eq!(arms[0], RectF::new(619.0, 523.0, 627.0, 619.0));
        assert_eq!(arms[1], RectF::new(619.0, 627.0, 627.0, 723.0));
        assert_eq!(arms[2], RectF::new(523.0, 619.0, 619.0, 627.0));
        assert_eq!(arms[3], RectF::new(627.0, 619.0, 723.0, 627.0));

        for arm in arms {
            assert!(
                arm.intersect(cell).is_none(),
                "crosshair overlaps center pixel: {arm:?}"
            );
        }
    }

    #[test]
    fn loupe_center_cell_matches_inclusive_selection_endpoints() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let anchor = PointI::new(600, 400);
        let current = PointI::new(800, 600);
        let selection = RectI::from_inclusive_points(anchor, current, canvas).unwrap();
        let zero = PointI::new(0, 0);

        for zoom in LOUPE_ZOOM_LEVELS {
            let zoom = zoom as f32;
            for endpoint in [anchor, current] {
                let (src, dest, rects) =
                    loupe_layout(endpoint, canvas, Some(selection), None, zoom, zero);
                let cell = loupe_center_cell(rects.content, zoom, zero);
                let cursor_cell = RectF::new(
                    dest.left + (endpoint.x - src.left) as f32 * zoom,
                    dest.top + (endpoint.y - src.top) as f32 * zoom,
                    dest.left + (endpoint.x - src.left + 1) as f32 * zoom,
                    dest.top + (endpoint.y - src.top + 1) as f32 * zoom,
                );

                assert_eq!(cell, cursor_cell, "cell shifted from endpoint {endpoint:?}");
                assert!(selection.contains_point(endpoint));
                for strip in
                    loupe_selection_border_rects(src, dest, Some(selection), zoom, rects.content)
                {
                    assert!(
                        strip.intersect(cell).is_none(),
                        "selection border covers the endpoint cell: {strip:?}"
                    );
                }
                for arm in loupe_crosshair_rects(rects.content, zoom, zero) {
                    assert!(arm.intersect(cell).is_none());
                }
            }

            // Clipped sample windows near the canvas borders still center the
            // cursor pixel cell and map it back to the same screen pixel.
            for cursor in [
                PointI::new(0, 0),
                PointI::new(3, 500),
                PointI::new(1919, 1079),
            ] {
                let (src, dest, rects) = loupe_layout(cursor, canvas, None, None, zoom, zero);
                let cell = loupe_center_cell(rects.content, zoom, zero);
                assert!(cell.left >= dest.left && cell.right <= dest.right);
                assert!(cell.top >= dest.top && cell.bottom <= dest.bottom);
                let source_left = src.left as f32 + (cell.left - dest.left) / zoom;
                let source_top = src.top as f32 + (cell.top - dest.top) / zoom;
                assert!((source_left - cursor.x as f32).abs() < 1e-3);
                assert!((source_top - cursor.y as f32).abs() < 1e-3);
            }
        }
    }

    #[test]
    fn loupe_color_format_cycles_rgb_hex_hsl_hsv() {
        let rgb = [234, 198, 72];
        assert_eq!(LoupeColorFormat::Rgb.format(rgb), "234, 198, 72");
        assert_eq!(LoupeColorFormat::Hex.format(rgb), "#EAC648");
        assert_eq!(LoupeColorFormat::Hsl.format(rgb), "hsl(47, 79%, 60%)");
        assert_eq!(LoupeColorFormat::Hsv.format(rgb), "hsv(47, 69%, 92%)");
        assert_eq!(LoupeColorFormat::Rgb.toggled(), LoupeColorFormat::Hex);
        assert_eq!(LoupeColorFormat::Hex.toggled(), LoupeColorFormat::Hsl);
        assert_eq!(LoupeColorFormat::Hsl.toggled(), LoupeColorFormat::Hsv);
        assert_eq!(LoupeColorFormat::Hsv.toggled(), LoupeColorFormat::Rgb);
        assert_eq!(
            LoupeColorFormat::Hsl.format([255, 0, 0]),
            "hsl(0, 100%, 50%)"
        );
        assert_eq!(
            LoupeColorFormat::Hsl.format([0, 255, 0]),
            "hsl(120, 100%, 50%)"
        );
        assert_eq!(
            LoupeColorFormat::Hsl.format([0, 0, 255]),
            "hsl(240, 100%, 50%)"
        );
        assert_eq!(
            LoupeColorFormat::Hsl.format([128, 128, 128]),
            "hsl(0, 0%, 50%)"
        );
        assert_eq!(LoupeColorFormat::Hsl.format([0, 0, 0]), "hsl(0, 0%, 0%)");
        assert_eq!(
            LoupeColorFormat::Hsl.format([255, 255, 255]),
            "hsl(0, 0%, 100%)"
        );
        assert_eq!(
            LoupeColorFormat::Hsv.format([255, 0, 0]),
            "hsv(0, 100%, 100%)"
        );
        assert_eq!(
            LoupeColorFormat::Hsv.format([0, 255, 0]),
            "hsv(120, 100%, 100%)"
        );
        assert_eq!(
            LoupeColorFormat::Hsv.format([0, 0, 255]),
            "hsv(240, 100%, 100%)"
        );
        assert_eq!(
            LoupeColorFormat::Hsv.format([128, 128, 128]),
            "hsv(0, 0%, 50%)"
        );
        assert_eq!(LoupeColorFormat::Hsv.format([0, 0, 0]), "hsv(0, 0%, 0%)");
        assert_eq!(
            LoupeColorFormat::Hsv.format([255, 255, 255]),
            "hsv(0, 0%, 100%)"
        );
    }

    #[test]
    fn loupe_readout_rows_share_the_same_left_margin() {
        let info = RectI::new(100, 200, 304, 244);
        let readout = loupe_readout_rects(info);
        assert_eq!(readout.coord.left, info.left + LOUPE_INFO_TEXT_MARGIN);
        assert_eq!(readout.swatch.left, readout.coord.left);
        assert_eq!(readout.color.left, readout.swatch.right + LOUPE_SWATCH_GAP);
        assert_eq!(readout.coord.top, info.top);
        assert_eq!(readout.swatch.top, info.top + 25);
        assert_eq!(readout.swatch.bottom, info.top + 41);
        assert_eq!(readout.color.top, info.top + 22);
        assert_eq!(readout.color.bottom, info.bottom);
        assert!(readout.color.right <= info.right);
    }
}
