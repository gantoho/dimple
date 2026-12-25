//! M0 validity check: drop and recreate the complete D3D/DXGI/D2D stack from
//! the CPU frame, matching the recovery shape needed after a device loss.

use dimple_core::{Bitmap, RectI};
use dimple_render::{GpuContext, OverlayRenderer};
use dimple_win::os::{ComApartment, try_enable_per_monitor_v2};
use dimple_win::window::{Window, WindowConfig, WindowKind};

const WIDTH: u32 = 64;
const HEIGHT: u32 = 64;

#[test]
#[ignore = "requires an interactive Windows desktop and D3D11/DXGI"]
fn gpu_stack_can_be_rebuilt_from_the_cpu_frame() {
    let _ = try_enable_per_monitor_v2();
    let _com = ComApartment::initialize().expect("COM apartment");

    let config = WindowConfig {
        title: "Dimple M0 rebuild check",
        bounds: RectI::from_xywh(100, 100, WIDTH as i32, HEIGHT as i32),
        kind: WindowKind::Overlay,
        visible: false,
    };
    let window = Window::create(&config, |_| {}).expect("create hidden test window");
    let frame = test_frame();

    // First complete device stack.
    {
        let gpu = GpuContext::new().expect("first GPU stack");
        let mut renderer = OverlayRenderer::new(&gpu, window.handle().raw_handle(), WIDTH, HEIGHT)
            .expect("first overlay renderer");
        renderer.set_frame(&frame).expect("upload first frame");
        renderer.render(None, None).expect("present first frame");
    }

    // A device-lost rebuild has no GPU state to carry over. The CPU frame must
    // be sufficient to recreate everything.
    {
        let gpu = GpuContext::new().expect("rebuilt GPU stack");
        let mut renderer = OverlayRenderer::new(&gpu, window.handle().raw_handle(), WIDTH, HEIGHT)
            .expect("rebuilt overlay renderer");
        renderer.set_frame(&frame).expect("upload rebuilt frame");
        renderer.render(None, None).expect("present rebuilt frame");
    }
}

fn test_frame() -> Bitmap {
    let mut frame = Bitmap::new(WIDTH, HEIGHT).expect("test frame");
    for (index, pixel) in frame
        .data_mut()
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .enumerate()
    {
        let x = (index as u32) % WIDTH;
        pixel[0] = 200;
        pixel[1] = 80;
        pixel[2] = (x * 3) as u8;
        pixel[3] = 255;
    }
    frame
}
