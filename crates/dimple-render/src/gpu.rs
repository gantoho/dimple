//! Shared graphics device.
//!
//! A [`GpuContext`] is created on demand by the UI thread and owns the Direct3D
//! 11, DXGI, Direct2D and DirectWrite objects shared by overlay windows. It is
//! deliberately `!Send`/`!Sync`: Direct2D device resources in this project are
//! UI-thread-owned.

use std::marker::PhantomData;
use std::rc::Rc;

use windows::Win32::Foundation::{E_FAIL, HMODULE, HWND};
use windows::Win32::Graphics::Direct2D::{
    D2D1_FACTORY_TYPE_SINGLE_THREADED, D2D1CreateFactory, ID2D1Device, ID2D1Factory1,
};
use windows::Win32::Graphics::Direct3D::{
    D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_10_0,
    D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_11_0,
};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_SDK_VERSION, D3D11CreateDevice, ID3D11Device,
};
use windows::Win32::Graphics::DirectWrite::{
    DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory,
};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIDevice, IDXGIFactory2};
use windows::core::{Error, Interface};

use crate::error::{RenderError, RenderResultExt};

/// The shared D3D11/DXGI/D2D device stack for one capture or pin session.
pub struct GpuContext {
    dxgi_device: IDXGIDevice,
    dxgi_factory: IDXGIFactory2,
    d2d_factory: ID2D1Factory1,
    d2d_device: ID2D1Device,
    dwrite_factory: IDWriteFactory,
    software: bool,
    _thread_affine: PhantomData<Rc<()>>,
}

impl GpuContext {
    /// Creates a hardware device, falling back to the Windows Advanced
    /// Rasterization Platform (WARP) when hardware device creation fails.
    pub fn new() -> Result<Self, RenderError> {
        Self::create_with_fallback(
            || Self::create_with_driver(D3D_DRIVER_TYPE_HARDWARE),
            || Self::create_with_driver(D3D_DRIVER_TYPE_WARP),
        )
    }

    fn create_with_fallback<H, W>(hardware: H, warp: W) -> Result<Self, RenderError>
    where
        H: FnOnce() -> Result<Self, RenderError>,
        W: FnOnce() -> Result<Self, RenderError>,
    {
        match hardware() {
            Ok(context) => Ok(context),
            Err(hardware_error) => match warp() {
                Ok(context) => Ok(context),
                Err(warp_error) => Err(RenderError::DeviceUnavailable {
                    hardware: hardware_error.to_string(),
                    warp: warp_error.to_string(),
                }),
            },
        }
    }

    fn create_with_driver(driver: D3D_DRIVER_TYPE) -> Result<Self, RenderError> {
        let feature_levels = [
            D3D_FEATURE_LEVEL_11_0,
            D3D_FEATURE_LEVEL_10_1,
            D3D_FEATURE_LEVEL_10_0,
        ];

        let mut device: Option<ID3D11Device> = None;
        // SAFETY: The output pointer is valid. A null adapter selects the
        // default adapter; software-only WARP also uses a null adapter and no
        // software module. The feature-level slice is alive for the call.
        unsafe {
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                Some(&feature_levels),
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
        }
        .context("D3D11CreateDevice")?;

        let device = device.ok_or_else(|| {
            RenderError::api(
                "D3D11CreateDevice",
                Error::new(E_FAIL, "no ID3D11Device was returned"),
            )
        })?;

        // SAFETY: `ID3D11Device` implements IDXGIDevice on the same COM object.
        let dxgi_device = device
            .cast::<IDXGIDevice>()
            .context("ID3D11Device::cast<IDXGIDevice>")?;

        // SAFETY: No factory options are requested; the function returns a
        // factory interface for the requested type.
        let d2d_factory: ID2D1Factory1 =
            unsafe { D2D1CreateFactory(D2D1_FACTORY_TYPE_SINGLE_THREADED, None) }
                .context("D2D1CreateFactory")?;

        // SAFETY: The DXGI device and factory are live and belong to this
        // thread's single-threaded Direct2D device.
        let d2d_device = unsafe { d2d_factory.CreateDevice(&dxgi_device) }
            .context("ID2D1Factory1::CreateDevice")?;

        // SAFETY: This creates a DXGI 1.1 factory for the current adapter
        // enumeration. It does not depend on the D3D device.
        let dxgi_factory =
            unsafe { CreateDXGIFactory1::<IDXGIFactory2>() }.context("CreateDXGIFactory1")?;

        // SAFETY: DWrite returns a factory interface for the requested type.
        let dwrite_factory =
            unsafe { DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED) }
                .context("DWriteCreateFactory")?;

        Ok(Self {
            dxgi_device,
            dxgi_factory,
            d2d_factory,
            d2d_device,
            dwrite_factory,
            software: driver == D3D_DRIVER_TYPE_WARP,
            _thread_affine: PhantomData,
        })
    }

    /// True when the device was created with WARP instead of hardware.
    pub fn is_software(&self) -> bool {
        self.software
    }

    /// Shared DirectWrite factory for text layout.
    pub fn dwrite_factory(&self) -> &IDWriteFactory {
        &self.dwrite_factory
    }

    pub(crate) fn dxgi_device(&self) -> &IDXGIDevice {
        &self.dxgi_device
    }

    pub(crate) fn dxgi_factory(&self) -> &IDXGIFactory2 {
        &self.dxgi_factory
    }

    pub(crate) fn d2d_factory(&self) -> &ID2D1Factory1 {
        &self.d2d_factory
    }

    pub(crate) fn d2d_device(&self) -> &ID2D1Device {
        &self.d2d_device
    }
}

/// Converts a raw window handle value into an `HWND` for device creation.
pub(crate) fn hwnd_value(hwnd: isize) -> HWND {
    HWND(hwnd as *mut core::ffi::c_void)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn can_create_a_warp_device_stack() {
        let context = GpuContext::create_with_driver(D3D_DRIVER_TYPE_WARP)
            .expect("WARP graphics device should be available");
        assert!(context.is_software());
    }

    #[test]
    fn falls_back_to_warp_when_hardware_creation_fails() {
        let context = GpuContext::create_with_fallback(
            || {
                Err(RenderError::api(
                    "synthetic hardware",
                    Error::new(E_FAIL, "hardware device missing"),
                ))
            },
            || GpuContext::create_with_driver(D3D_DRIVER_TYPE_WARP),
        )
        .expect("failed hardware creation should fall back to WARP");
        assert!(context.is_software());
    }

    #[test]
    fn reports_both_driver_errors_when_warp_fails_too() {
        let error = GpuContext::create_with_fallback(
            || {
                Err(RenderError::api(
                    "synthetic hardware",
                    Error::new(E_FAIL, "hardware device missing"),
                ))
            },
            || {
                Err(RenderError::api(
                    "synthetic warp",
                    Error::new(E_FAIL, "warp device missing"),
                ))
            },
        )
        .err()
        .expect("both drivers failing must return an error");
        match error {
            RenderError::DeviceUnavailable { hardware, warp } => {
                assert!(hardware.contains("hardware device missing"), "{hardware}");
                assert!(warp.contains("warp device missing"), "{warp}");
            }
            other => panic!("expected DeviceUnavailable, got {other:?}"),
        }
    }
}
