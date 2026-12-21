//! GPU-backed screenshot overlay surface.

use std::marker::PhantomData;
use std::rc::Rc;

use dimple_core::{Annotation, Bitmap, PointI, RectI};
use windows::Win32::Graphics::Direct2D::Common::{
    D2D_RECT_F, D2D_SIZE_U, D2D1_ALPHA_MODE_IGNORE, D2D1_ALPHA_MODE_PREMULTIPLIED, D2D1_COLOR_F,
    D2D1_PIXEL_FORMAT,
};
use windows::Win32::Graphics::Direct2D::{
    D2D1_BITMAP_OPTIONS_CANNOT_DRAW, D2D1_BITMAP_OPTIONS_NONE, D2D1_BITMAP_OPTIONS_TARGET,
    D2D1_BITMAP_PROPERTIES1, D2D1_DEVICE_CONTEXT_OPTIONS_NONE, D2D1_DRAW_TEXT_OPTIONS_NONE,
    D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR, D2D1_UNIT_MODE_PIXELS, ID2D1Bitmap, ID2D1Bitmap1,
    ID2D1DeviceContext, ID2D1Factory1, ID2D1SolidColorBrush, ID2D1StrokeStyle,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FONT_STRETCH_NORMAL, DWRITE_FONT_STYLE_NORMAL, DWRITE_FONT_WEIGHT_NORMAL,
    DWRITE_MEASURING_MODE_NATURAL, DWRITE_PARAGRAPH_ALIGNMENT_CENTER, DWRITE_TEXT_ALIGNMENT_CENTER,
    DWRITE_WORD_WRAPPING_NO_WRAP, IDWriteTextFormat,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM};
use windows::Win32::Graphics::Dxgi::{
    DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1, DXGI_SWAP_CHAIN_FLAG,
    DXGI_SWAP_EFFECT_FLIP_DISCARD, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGISurface, IDXGISwapChain1,
};
use windows::core::Interface;
use windows::core::PCWSTR;

use crate::annotations::{
    AnnotationTarget, DrawScope, create_annotation_brush, create_annotation_stroke,
    draw_annotations,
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

const HINT_TEXT: &str = "拖动框选 · 移动鼠标识别顶层窗口，点击选中 · Esc 取消";
const HINT_WIDTH: f32 = 640.0;
const HINT_HEIGHT: f32 = 40.0;
const HINT_TOP: f32 = 24.0;

const SWAP_CHAIN_BUFFER_COUNT: u32 = 2;
const BORDER_WIDTH: i32 = 2;

// Pointer assist (magnifier + crosshair) geometry, ADR-0020.
const LOUPE_ZOOM: i32 = 8;
const LOUPE_SPAN: i32 = 25;
const LOUPE_SIZE: i32 = LOUPE_ZOOM * LOUPE_SPAN;
const LOUPE_OFFSET: i32 = 20;
const ASSIST_OUTLINE_COLOR: D2D1_COLOR_F = D2D1_COLOR_F {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 1.0,
};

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
    pub cursor: Option<PointI>,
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
    preview_border_brush: ID2D1SolidColorBrush,
    hint_background_brush: ID2D1SolidColorBrush,
    assist_outline_brush: ID2D1SolidColorBrush,
    annotation_brush: ID2D1SolidColorBrush,
    annotation_stroke: ID2D1StrokeStyle,
    d2d_factory: ID2D1Factory1,
    hint_format: IDWriteTextFormat,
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
        let hint_format = create_hint_format(gpu)?;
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
            preview_border_brush,
            hint_background_brush,
            assist_outline_brush,
            annotation_brush,
            annotation_stroke,
            d2d_factory: gpu.d2d_factory().clone(),
            hint_format,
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
            cursor: None,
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
        let OverlayScene {
            selection,
            preview,
            annotations,
            draft,
            handles,
            selected_outline,
            cursor,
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
            if let Some(cursor) = cursor {
                draw_crosshair(
                    &self.context,
                    cursor,
                    canvas,
                    &self.hint_background_brush,
                    &self.assist_outline_brush,
                );
            }

            if let Some((region, border_brush)) = highlighted {
                draw_border(&self.context, region, border_brush);
                if let Some(outline) = selected_outline {
                    draw_border(&self.context, outline, &self.preview_border_brush);
                }
            }

            if selection.is_some() {
                draw_handles(
                    &self.context,
                    handles,
                    &self.hint_background_brush,
                    &self.border_brush,
                );
            }

            // The magnifier is the topmost overlay element so its magnified
            // content is never covered by the outline, handles or crosshair.
            if let (Some(frame), Some(cursor)) = (frame, cursor) {
                draw_loupe(
                    &self.context,
                    frame,
                    cursor,
                    canvas,
                    selection,
                    toolbar,
                    &self.hint_background_brush,
                    &self.assist_outline_brush,
                    &self.border_brush,
                );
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

        // SAFETY: Present is called on the UI thread with a valid swap chain.
        let present = unsafe { self.swap_chain.Present(1, DXGI_PRESENT(0)) };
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

fn create_hint_format(gpu: &GpuContext) -> Result<IDWriteTextFormat, RenderError> {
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
            16.0,
            PCWSTR(locale.as_ptr()),
        )
    }
    .context("IDWriteFactory::CreateTextFormat")?;

    // SAFETY: The format is a fresh object owned by this renderer.
    unsafe { format.SetTextAlignment(DWRITE_TEXT_ALIGNMENT_CENTER) }
        .context("IDWriteTextFormat::SetTextAlignment")?;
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

fn draw_border(context: &ID2D1DeviceContext, selection: RectI, brush: &ID2D1SolidColorBrush) {
    let border_x = BORDER_WIDTH.min(selection.width());
    let border_y = BORDER_WIDTH.min(selection.height());

    let strips = [
        RectI::new(
            selection.left,
            selection.top,
            selection.right,
            selection.top + border_y,
        ),
        RectI::new(
            selection.left,
            selection.bottom - border_y,
            selection.right,
            selection.bottom,
        ),
        RectI::new(
            selection.left,
            selection.top,
            selection.left + border_x,
            selection.bottom,
        ),
        RectI::new(
            selection.right - border_x,
            selection.top,
            selection.right,
            selection.bottom,
        ),
    ];

    for strip in strips {
        if strip.is_empty() {
            continue;
        }
        let rect = selection_to_d2d(strip);
        // SAFETY: The context is in a BeginDraw/EndDraw block and the brush is
        // owned by the same context.
        unsafe {
            context.FillRectangle(&rect, brush);
        }
    }
}

/// Draws selection resize handles as small filled squares with an outline.
/// Each handle is drawn as an outline-colored rectangle with a fill-colored
/// inset, avoiding per-shape stroke styles.
/// Computes the magnifier source, destination and outer box rectangles.
///
/// The `LOUPE_SPAN × LOUPE_SPAN` source window is centered on the cursor
/// pixel, so that pixel sits in the exact center cell of the loupe. Near
/// screen edges the source is clipped to `canvas` and the destination shifts
/// by the same amount, keeping the cursor pixel's true position visible.
///
/// The box is placed on the side of the cursor with the least overlap with
/// the selection interior and the toolbar, so the magnifier never covers the
/// preview it exists to serve (e.g. anchors on the top/left edges put the
/// loupe outside the selection).
fn loupe_layout(
    cursor: PointI,
    canvas: RectI,
    selection: Option<RectI>,
    toolbar: Option<RectI>,
) -> (RectI, RectI, RectI) {
    let half = LOUPE_SPAN / 2;
    let raw = RectI::new(
        cursor.x - half,
        cursor.y - half,
        cursor.x - half + LOUPE_SPAN,
        cursor.y - half + LOUPE_SPAN,
    );
    let src = raw.intersect(&canvas).unwrap_or(raw);

    let clamp = |mut left: i32, mut top: i32| {
        left = left.clamp(canvas.left, (canvas.right - LOUPE_SIZE).max(canvas.left));
        top = top.clamp(canvas.top, (canvas.bottom - LOUPE_SIZE).max(canvas.top));
        RectI::new(left, top, left + LOUPE_SIZE, top + LOUPE_SIZE)
    };
    let overlap = |rect: &RectI| {
        let mut area = 0i64;
        for avoid in [selection, toolbar].into_iter().flatten() {
            if let Some(hit) = rect.intersect(&avoid) {
                area += i64::from(hit.width()) * i64::from(hit.height());
            }
        }
        area
    };
    let ideals = [
        (cursor.x + LOUPE_OFFSET, cursor.y + LOUPE_OFFSET),
        (
            cursor.x - LOUPE_OFFSET - LOUPE_SIZE,
            cursor.y + LOUPE_OFFSET,
        ),
        (
            cursor.x + LOUPE_OFFSET,
            cursor.y - LOUPE_OFFSET - LOUPE_SIZE,
        ),
        (
            cursor.x - LOUPE_OFFSET - LOUPE_SIZE,
            cursor.y - LOUPE_OFFSET - LOUPE_SIZE,
        ),
    ];
    let placed: Vec<(RectI, i64)> = ideals
        .iter()
        .map(|(left, top)| {
            let box_rect = clamp(*left, *top);
            let drift =
                i64::from((box_rect.left - *left).abs()) + i64::from((box_rect.top - *top).abs());
            (box_rect, drift)
        })
        .collect();
    let box_rect = placed
        .iter()
        .min_by_key(|(rect, drift)| (overlap(rect), *drift))
        .map(|(rect, _)| *rect)
        .unwrap_or_else(|| clamp(cursor.x + LOUPE_OFFSET, cursor.y + LOUPE_OFFSET));

    let destination = RectI::new(
        box_rect.left + (src.left - raw.left) * LOUPE_ZOOM,
        box_rect.top + (src.top - raw.top) * LOUPE_ZOOM,
        box_rect.left + (src.right - raw.left) * LOUPE_ZOOM,
        box_rect.top + (src.bottom - raw.top) * LOUPE_ZOOM,
    );
    (src, destination, box_rect)
}

/// Marker strips showing where the selection border passes through the
/// magnifier, mapped from overlay pixels to magnified cells.
fn selection_marks_in_loupe(
    destination: RectI,
    selection: Option<RectI>,
    src: RectI,
) -> Vec<RectI> {
    let Some(selection) = selection else {
        return Vec::new();
    };
    let mut marks = Vec::new();
    for x in [selection.left, selection.right] {
        if x >= src.left && x < src.right {
            let lx = destination.left + (x - src.left) * LOUPE_ZOOM;
            marks.push(RectI::new(lx, destination.top, lx + 2, destination.bottom));
        }
    }
    for y in [selection.top, selection.bottom] {
        if y >= src.top && y < src.bottom {
            let ly = destination.top + (y - src.top) * LOUPE_ZOOM;
            marks.push(RectI::new(destination.left, ly, destination.right, ly + 2));
        }
    }
    marks
}

/// Draws the crosshair at the cursor (dark backing, light core). It is drawn
/// beneath the selection outline so the border lines stay visible.
fn draw_crosshair(
    context: &ID2D1DeviceContext,
    cursor: PointI,
    canvas: RectI,
    fill: &ID2D1SolidColorBrush,
    outline: &ID2D1SolidColorBrush,
) {
    let strips = [
        RectI::new(cursor.x - 1, canvas.top, cursor.x + 1, canvas.bottom),
        RectI::new(canvas.left, cursor.y - 1, canvas.right, cursor.y + 1),
    ];
    for strip in strips {
        let rect = selection_to_d2d(strip);
        // SAFETY: Inside BeginDraw/EndDraw; brushes are owned by the renderer.
        unsafe {
            context.FillRectangle(&rect, outline);
        }
    }
    let cores = [
        RectI::new(cursor.x, canvas.top, cursor.x + 1, canvas.bottom),
        RectI::new(canvas.left, cursor.y, canvas.right, cursor.y + 1),
    ];
    for core in cores {
        let rect = selection_to_d2d(core);
        // SAFETY: Same as above.
        unsafe {
            context.FillRectangle(&rect, fill);
        }
    }
}

/// Draws the magnifier loupe sampling the frozen frame (never the live
/// screen), with the selection border position marked inside.
#[allow(clippy::too_many_arguments)]
fn draw_loupe(
    context: &ID2D1DeviceContext,
    frame: &ID2D1Bitmap,
    cursor: PointI,
    canvas: RectI,
    selection: Option<RectI>,
    toolbar: Option<RectI>,
    fill: &ID2D1SolidColorBrush,
    outline: &ID2D1SolidColorBrush,
    accent: &ID2D1SolidColorBrush,
) {
    let (src, destination, box_rect) = loupe_layout(cursor, canvas, selection, toolbar);
    // Box: light backing, dark border, magnified frozen frame, accent marks.
    let outer = selection_to_d2d(box_rect);
    let inner = selection_to_d2d(RectI::new(
        box_rect.left + 2,
        box_rect.top + 2,
        box_rect.right - 2,
        box_rect.bottom - 2,
    ));
    // SAFETY: Same as above; `frame` is the renderer's frozen frame bitmap.
    unsafe {
        context.FillRectangle(&outer, outline);
        context.FillRectangle(&inner, fill);
        context.DrawBitmap(
            frame,
            Some(&selection_to_d2d(destination)),
            1.0,
            D2D1_INTERPOLATION_MODE_NEAREST_NEIGHBOR,
            Some(&selection_to_d2d(src)),
            None,
        );
    }

    // Show where the selection border passes through the magnified view so
    // the user can preview the selection position while nudging handles.
    for mark in selection_marks_in_loupe(destination, selection, src) {
        let rect = selection_to_d2d(mark);
        // SAFETY: Same as above.
        unsafe {
            context.FillRectangle(&rect, accent);
        }
    }

    // The cursor pixel cell sits at the box center by construction.
    let cell = RectI::new(
        box_rect.left + (LOUPE_SPAN / 2) * LOUPE_ZOOM,
        box_rect.top + (LOUPE_SPAN / 2) * LOUPE_ZOOM,
        box_rect.left + (LOUPE_SPAN / 2 + 1) * LOUPE_ZOOM,
        box_rect.top + (LOUPE_SPAN / 2 + 1) * LOUPE_ZOOM,
    );
    let cell_strips = [
        RectI::new(cell.left, cell.top, cell.right, cell.top + 2),
        RectI::new(cell.left, cell.bottom - 2, cell.right, cell.bottom),
        RectI::new(cell.left, cell.top, cell.left + 2, cell.bottom),
        RectI::new(cell.right - 2, cell.top, cell.right, cell.bottom),
    ];
    for strip in cell_strips {
        let rect = selection_to_d2d(strip);
        // SAFETY: Same as above.
        unsafe {
            context.FillRectangle(&rect, accent);
        }
    }
}

fn draw_handles(
    context: &ID2D1DeviceContext,
    handles: &[RectI],
    fill: &ID2D1SolidColorBrush,
    outline: &ID2D1SolidColorBrush,
) {
    for handle in handles {
        if handle.is_empty() {
            continue;
        }
        let outer = selection_to_d2d(*handle);
        let inset = BORDER_WIDTH
            .min(handle.width() / 2)
            .min(handle.height() / 2);
        let inner_rect = RectI::new(
            handle.left + inset,
            handle.top + inset,
            handle.right - inset,
            handle.bottom - inset,
        );
        // SAFETY: The context is in a BeginDraw/EndDraw block and the brushes
        // are owned by the same context.
        unsafe {
            context.FillRectangle(&outer, outline);
            if !inner_rect.is_empty() {
                context.FillRectangle(&selection_to_d2d(inner_rect), fill);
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
    fn loupe_centers_the_cursor_pixel_and_flips_near_edges() {
        let canvas = RectI::new(0, 0, 1920, 1080);

        // Middle of the screen: full LOUPE_SPAN source, box at cursor +
        // offset, destination exactly fills the box (cursor cell centered).
        let (src, dest, box_rect) = loupe_layout(PointI::new(500, 500), canvas, None, None);
        assert_eq!(src, RectI::new(488, 488, 513, 513));
        assert_eq!(box_rect, RectI::new(520, 520, 720, 720));
        assert_eq!(dest, box_rect);

        // Bottom-right corner: the box flips to the top-left of the cursor.
        let (_, _, box_rect) = loupe_layout(PointI::new(1910, 1070), canvas, None, None);
        assert_eq!(
            box_rect,
            RectI::new(
                1910 - 20 - LOUPE_SIZE,
                1070 - 20 - LOUPE_SIZE,
                1910 - 20,
                1070 - 20
            )
        );

        // Left edge: the source clips at the canvas and the destination
        // shifts by the clipped amount, keeping the cursor pixel's position.
        let (src, dest, box_rect) = loupe_layout(PointI::new(3, 500), canvas, None, None);
        assert_eq!(src, RectI::new(0, 488, 16, 513));
        assert_eq!(dest.left, box_rect.left + 9 * LOUPE_ZOOM);
        assert_eq!(dest.top, box_rect.top);
    }

    #[test]
    fn loupe_moves_outside_the_selection_for_top_left_anchors() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let selection = RectI::new(300, 300, 900, 900);

        // Anchors on the top-left corner, the top edge and the left edge all
        // place the loupe outside the selection instead of covering it.
        for cursor in [
            PointI::new(300, 300),
            PointI::new(600, 300),
            PointI::new(300, 600),
        ] {
            let (_, _, box_rect) = loupe_layout(cursor, canvas, Some(selection), None);
            assert!(
                box_rect.intersect(&selection).is_none(),
                "loupe at {cursor:?} overlaps the selection: {box_rect:?}"
            );
        }
    }

    #[test]
    fn loupe_avoids_the_toolbar() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let toolbar = RectI::new(0, 900, 1920, 1080);
        let cursor = PointI::new(500, 880);
        let (_, _, box_rect) = loupe_layout(cursor, canvas, None, Some(toolbar));
        assert!(box_rect.intersect(&toolbar).is_none());
    }

    #[test]
    fn selection_marks_map_border_positions_into_the_loupe() {
        let canvas = RectI::new(0, 0, 1920, 1080);
        let selection = RectI::new(500, 480, 510, 600);
        let (src, dest, _) = loupe_layout(PointI::new(505, 500), canvas, Some(selection), None);
        let marks = selection_marks_in_loupe(dest, Some(selection), src);

        // Both vertical edges fall inside the 25px source window; the
        // horizontal edges are outside it and produce no marks.
        assert_eq!(marks.len(), 2);
        assert_eq!(marks[0].left, dest.left + (500 - src.left) * LOUPE_ZOOM);
        assert_eq!(marks[1].left, dest.left + (510 - src.left) * LOUPE_ZOOM);
        assert_eq!(marks[0].top, dest.top);
        assert_eq!(marks[0].bottom, dest.bottom);
    }
}
