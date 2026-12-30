//! What Windows composes for us: black at the bottom, the video, a softened copy of it under each glass,
//! and the interface above. Nothing is copied by the processor, and an HDR video stays HDR.

use anyhow::{Context, Result};
use gpui::{UnderGlass, Underlay};
use windows::Win32::Graphics::{
    Direct2D::Common::D2D1_BORDER_MODE_HARD,
    DirectComposition::{
        DCOMPOSITION_BORDER_MODE_SOFT, IDCompositionDevice3, IDCompositionGaussianBlurEffect,
        IDCompositionRectangleClip, IDCompositionVisual2, IDCompositionVisual3,
    },
    Dxgi::{
        Common::{DXGI_ALPHA_MODE_IGNORE, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC},
        DXGI_PRESENT, DXGI_SCALING_STRETCH, DXGI_SWAP_CHAIN_DESC1,
        DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL, DXGI_USAGE_RENDER_TARGET_OUTPUT, IDXGIDevice,
        IDXGIFactory2, IDXGISwapChain,
    },
};
use windows::core::Interface;
use windows_numerics::Matrix3x2;

/// A blur reads this many times its size around what it shows.
const REACH: f32 = 3.;
/// Pixels on each side of the black picture, and how much it is stretched: wider than any window.
const NIGHT: u32 = 8;
const NIGHT_SCALE: f32 = 4096.;

struct Layer {
    /// Cut to the shape of the glass, after the blur.
    outer: IDCompositionVisual3,
    shape: IDCompositionRectangleClip,
    /// The video, cut to what the blur reads: it would soften the whole of it otherwise.
    inner: IDCompositionVisual2,
    near: IDCompositionRectangleClip,
    blur: IDCompositionGaussianBlurEffect,
    shown: Option<UnderGlass>,
}

pub(super) struct Underlayer {
    device: IDCompositionDevice3,
    graphics: IDXGIDevice,
    /// Holds the night, the light, the video, then the glasses.
    root: IDCompositionVisual2,
    /// Black, under everything: what is softened is never quite opaque, and the desktop would be seen
    /// through it. Made for the first video.
    night: Option<IDCompositionVisual2>,
    video: IDCompositionVisual2,
    /// Under the video.
    light: Option<Layer>,
    layers: Vec<Layer>,
    /// What is on screen, with the size of the pictures of the video.
    shown: (Underlay, [u32; 2]),
}

fn cut(clip: &IDCompositionRectangleClip, [left, top, right, bottom]: [f32; 4]) -> Result<()> {
    unsafe {
        clip.SetLeft2(left)?;
        clip.SetTop2(top)?;
        clip.SetRight2(right)?;
        clip.SetBottom2(bottom)?;
    }
    Ok(())
}

fn round(clip: &IDCompositionRectangleClip, radius: f32) -> Result<()> {
    unsafe {
        clip.SetTopLeftRadiusX2(radius)?;
        clip.SetTopLeftRadiusY2(radius)?;
        clip.SetTopRightRadiusX2(radius)?;
        clip.SetTopRightRadiusY2(radius)?;
        clip.SetBottomLeftRadiusX2(radius)?;
        clip.SetBottomLeftRadiusY2(radius)?;
        clip.SetBottomRightRadiusX2(radius)?;
        clip.SetBottomRightRadiusY2(radius)?;
    }
    Ok(())
}

impl Layer {
    fn new(device: &IDCompositionDevice3) -> Result<Self> {
        unsafe {
            let outer: IDCompositionVisual3 = device.CreateVisual()?.cast()?;
            let inner = device.CreateVisual()?;
            let (shape, near) = (device.CreateRectangleClip()?, device.CreateRectangleClip()?);
            let blur = device.CreateGaussianBlurEffect()?;
            blur.SetBorderMode(D2D1_BORDER_MODE_HARD)?;
            outer.SetClip(&shape)?;
            outer.SetBorderMode(DCOMPOSITION_BORDER_MODE_SOFT)?;
            inner.SetClip(&near)?;
            inner.SetEffect(&blur)?;
            outer.AddVisual(&inner, false, None)?;
            Ok(Self {
                outer,
                shape,
                inner,
                near,
                blur,
                shown: None,
            })
        }
    }

    /// `scale` and `corner`: from the pictures of the video to the window.
    fn show(&mut self, glass: &UnderGlass, scale: [f32; 2], corner: [f32; 2]) -> Result<()> {
        let bounds = &glass.bounds;
        let (left, top) = (bounds.origin.x.0, bounds.origin.y.0);
        let (right, bottom) = (left + bounds.size.width.0, top + bounds.size.height.0);
        cut(&self.shape, [left, top, right, bottom])?;
        let corner_radius = glass.corner.0.min(bounds.size.height.0 / 2.);
        round(&self.shape, corner_radius.max(0.))?;
        let reach = glass.blur.0 * REACH;
        let x = |x: f32| (x - corner[0]) / scale[0];
        let y = |y: f32| (y - corner[1]) / scale[1];
        let near = [
            x(left - reach),
            y(top - reach),
            x(right + reach),
            y(bottom + reach),
        ];
        cut(&self.near, near)?;
        unsafe {
            // In the pixels of the video, which may be stretched to the window.
            self.blur.SetStandardDeviation2(glass.blur.0 / scale[0].max(0.01))?;
            // At 1 exactly, Windows takes a shorter way that forgets the blur.
            self.outer.SetOpacity2(glass.opacity.min(0.996))?;
        }
        self.shown = Some(glass.clone());
        Ok(())
    }
}

impl Underlayer {
    pub(super) fn new(
        device: IDCompositionDevice3,
        graphics: IDXGIDevice,
        root: IDCompositionVisual2,
    ) -> Result<Self> {
        let video = unsafe { device.CreateVisual()? };
        Ok(Self {
            device,
            graphics,
            root,
            night: None,
            video,
            light: None,
            layers: Vec::new(),
            shown: Default::default(),
        })
    }

    fn night(&mut self) -> Result<IDCompositionVisual2> {
        if let Some(night) = &self.night {
            return Ok(night.clone());
        }
        let desc = DXGI_SWAP_CHAIN_DESC1 {
            Width: NIGHT,
            Height: NIGHT,
            Format: DXGI_FORMAT_B8G8R8A8_UNORM,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            BufferUsage: DXGI_USAGE_RENDER_TARGET_OUTPUT,
            BufferCount: 2,
            Scaling: DXGI_SCALING_STRETCH,
            SwapEffect: DXGI_SWAP_EFFECT_FLIP_SEQUENTIAL,
            // Opaque, whatever is in it.
            AlphaMode: DXGI_ALPHA_MODE_IGNORE,
            ..Default::default()
        };
        let stretched = Matrix3x2 {
            M11: NIGHT_SCALE,
            M22: NIGHT_SCALE,
            ..Default::default()
        };
        let night = unsafe {
            let factory: IDXGIFactory2 = self.graphics.GetAdapter()?.GetParent()?;
            // Its pictures are empty: black.
            let black = factory.CreateSwapChainForComposition(&self.graphics, &desc, None)?;
            black.Present(0, DXGI_PRESENT(0)).ok()?;
            let night = self.device.CreateVisual()?;
            night.SetContent(&black)?;
            night.SetTransform2(&stretched)?;
            night
        };
        self.night = Some(night.clone());
        Ok(night)
    }

    /// The video is on screen, and the next picture has none.
    pub(super) fn is_left_by(&self, wanted: &Underlay) -> bool {
        wanted.swap_chain == 0 && self.shown.0.swap_chain != 0
    }

    /// Follows the picture of the interface that is about to be shown. Windows shows both together,
    /// or one picture apart.
    pub(super) fn show(&mut self, wanted: &Underlay) -> Result<()> {
        if wanted.swap_chain == 0 {
            if self.shown.0.swap_chain != 0 {
                unsafe {
                    self.root.RemoveAllVisuals()?;
                    self.video.SetContent(None)?;
                    self.device.Commit()?;
                }
                self.layers.clear();
                self.light = None;
                self.shown = Default::default();
            }
            return Ok(());
        }
        let address = wanted.swap_chain as *mut std::ffi::c_void;
        // SAFETY: the interface keeps it alive as long as it gives it.
        let swap_chain = unsafe { IDXGISwapChain::from_raw_borrowed(&address) };
        let swap_chain = swap_chain.context("video without pictures")?;
        let size = {
            let desc = unsafe { swap_chain.GetDesc()? };
            [desc.BufferDesc.Width.max(1), desc.BufferDesc.Height.max(1)]
        };
        if self.shown.0 == *wanted && self.shown.1 == size {
            return Ok(());
        }
        let other_video = self.shown.0.swap_chain != wanted.swap_chain;
        let moved = other_video || self.shown.0.bounds != wanted.bounds || self.shown.1 != size;
        let night = self.night()?;
        if other_video {
            unsafe {
                self.root.RemoveAllVisuals()?;
                self.root.AddVisual(&night, false, None)?;
                self.video.SetContent(swap_chain)?;
                self.root.AddVisual(&self.video, false, None)?;
            }
            self.layers.clear();
            self.light = None;
        }
        let place = &wanted.bounds;
        let scale = [
            (place.size.width.0 / size[0] as f32).max(0.001),
            (place.size.height.0 / size[1] as f32).max(0.001),
        ];
        let corner = [place.origin.x.0, place.origin.y.0];
        let matrix = Matrix3x2 {
            M11: scale[0],
            M22: scale[1],
            M31: corner[0],
            M32: corner[1],
            ..Default::default()
        };
        if moved {
            unsafe { self.video.SetTransform2(&matrix)? };
        }
        match (&wanted.light, &mut self.light) {
            (None, None) => {}
            (None, Some(light)) => {
                unsafe { self.root.RemoveVisual(&light.outer)? };
                self.light = None;
            }
            (Some(glass), light) => {
                if light.is_none() {
                    let layer = Layer::new(&self.device)?;
                    unsafe {
                        layer.inner.SetContent(swap_chain)?;
                        self.root.AddVisual(&layer.outer, true, &night)?;
                    }
                    *light = Some(layer);
                }
                if let Some(layer) = light
                    && (moved || layer.shown.as_ref() != Some(glass))
                {
                    // A little larger than the window, so that its soft edges are out of it.
                    let room = [glass.bounds.size.width.0, glass.bounds.size.height.0];
                    let more = (room[0] / size[0] as f32).max(room[1] / size[1] as f32) * 1.08;
                    let corner = [0, 1].map(|n| (room[n] - size[n] as f32 * more) / 2.);
                    let matrix = Matrix3x2 {
                        M11: more,
                        M22: more,
                        M31: corner[0],
                        M32: corner[1],
                        ..Default::default()
                    };
                    unsafe { layer.inner.SetTransform2(&matrix)? };
                    layer.show(glass, [more; 2], corner)?;
                }
            }
        }
        while self.layers.len() < wanted.glasses.len() {
            let layer = Layer::new(&self.device)?;
            unsafe {
                layer.inner.SetContent(swap_chain)?;
                layer.inner.SetTransform2(&matrix)?;
                self.root.AddVisual(&layer.outer, false, None)?;
            }
            self.layers.push(layer);
        }
        for layer in self.layers.drain(wanted.glasses.len()..) {
            unsafe { self.root.RemoveVisual(&layer.outer)? };
        }
        for (layer, glass) in self.layers.iter_mut().zip(&wanted.glasses) {
            if moved {
                unsafe { layer.inner.SetTransform2(&matrix)? };
            }
            if moved || layer.shown.as_ref() != Some(glass) {
                layer.show(glass, scale, corner)?;
            }
        }
        unsafe { self.device.Commit()? };
        self.shown = (wanted.clone(), size);
        Ok(())
    }
}
